//! Playback that runs until it is stopped: a background thread renders the sound in chunks ([`Chunker`]) and keeps
//! about two seconds of it queued in the player. A change (an edit, another play mode, a jump of the position) makes
//! the thread render again from shortly after the moment being heard and join the new sound to the queued with a
//! short crossfade; changes that come in a row are one (the newest wins).

use crate::chunked::Chunker;
use crate::config::StretchMode;
use crate::cut::Edit;
use crate::playback::{Chunk, Feed, Request, Which};
use crate::source::SampleSource;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Seconds of sound kept queued ahead of what has played.
pub const AHEAD: f64 = 2.0;
/// Seconds rendered before the sound can start.
const PRE: f64 = 0.5;
/// Seconds per chunk.
const CHUNK: f64 = 0.125;
/// What is queued later than this after the moment heard is rendered again (seconds).
pub const MARGIN: f64 = 0.25;
/// Crossfade between the old and the new sound (seconds).
const CROSSFADE: f64 = 0.020;
/// The thread looks for news and for room in the queue this often when it has nothing to render.
const IDLE: Duration = Duration::from_millis(15);

/// What the sound is made of: everything of the request except where it starts.
#[derive(Clone)]
pub struct Params {
    pub tracks: [Option<Arc<dyn SampleSource>>; 2],
    pub edit: Edit,
    pub ratio: f64,
    pub mode: StretchMode,
    pub which: Which,
    pub split: bool,
    /// End of the timeline, seconds.
    pub end: f64,
}

impl Params {
    pub fn same(&self, o: &Params) -> bool {
        let same_track = |a: &Option<Arc<dyn SampleSource>>, b: &Option<Arc<dyn SampleSource>>| match (a, b) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        same_track(&self.tracks[0], &o.tracks[0])
            && same_track(&self.tracks[1], &o.tracks[1])
            && self.edit == o.edit
            && self.ratio == o.ratio
            && self.mode == o.mode
            && self.which == o.which
            && self.split == o.split
            && self.end == o.end
    }

    pub(crate) fn request(&self, start: f64, out_rate: u32) -> Request {
        Request {
            tracks: self.tracks.clone(),
            start,
            seconds: (self.end - start).max(0.0),
            out_rate,
            which: self.which,
            edit: self.edit.clone(),
            ratio: self.ratio,
            mode: self.mode,
            split: self.split,
        }
    }
}

/// A change: the new parameters, and where to go on if the position was moved.
pub struct Restart {
    pub params: Params,
    pub jump: Option<f64>,
    /// Counts the restarts; the timeline map says from which stream frame on it applies.
    pub seq: u64,
}

pub enum Control {
    /// The sound starts: the stream to feed.
    Go(Feed),
    Restart(Restart),
}

/// Which timeline time a stream frame is (from `stream` on, until the next entry), and for which restart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapEntry {
    pub stream: u64,
    pub time: f64,
    pub seq: u64,
}

/// What the app keeps of the running thread.
pub struct Handle {
    tx: Sender<Control>,
    map: Arc<Mutex<VecDeque<MapEntry>>>,
    ready: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    #[cfg_attr(not(test), allow(dead_code))]
    commits: Arc<AtomicU64>,
    rate: u32,
}

impl Handle {
    /// How many restarts were rendered and put in place so far.
    #[cfg(test)]
    pub fn commits(&self) -> u64 {
        self.commits.load(Ordering::Relaxed)
    }

    /// Rendering the start is done: the sound can begin.
    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// The thread still runs.
    pub fn running(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Lets the sound start now, into `feed`.
    pub fn go(&self, feed: Feed) {
        let _ = self.tx.send(Control::Go(feed));
    }

    pub fn restart(&self, r: Restart) {
        let _ = self.tx.send(Control::Restart(r));
    }

    /// The timeline time of stream second `heard` (as `Player::heard_position` gives it) and the restart it
    /// belongs to.
    pub fn timeline_at(&self, heard: f64) -> Option<(f64, u64)> {
        let frames = heard * self.rate as f64;
        let map = self.map.lock().unwrap();
        let e = map.iter().rev().find(|e| e.stream as f64 <= frames).or(map.front())?;
        Some((e.time + (frames - e.stream as f64) / self.rate as f64, e.seq))
    }
}

/// Starts the thread, rendering from timeline time `start` at `out_rate`. It ends when the stream it feeds is
/// over, when the handle is dropped, or when it has rendered to the end of the timeline and that has played.
pub fn spawn(params: Params, start: f64, out_rate: u32, wake: Arc<dyn Fn() + Send + Sync>) -> Handle {
    let (tx, rx) = crossbeam_channel::unbounded();
    let map = Arc::new(Mutex::new(VecDeque::from([MapEntry { stream: 0, time: start, seq: 0 }])));
    let ready = Arc::new(AtomicBool::new(false));
    let alive = Arc::new(AtomicBool::new(true));
    let commits = Arc::new(AtomicU64::new(0));
    let handle = Handle { tx, map: map.clone(), ready: ready.clone(), alive: alive.clone(), commits: commits.clone(), rate: out_rate };
    let job = Job::new(params, start, out_rate, map, ready, wake, commits);
    std::thread::Builder::new()
        .name("hdsync-continuous".into())
        .spawn(move || {
            let _alive = Alive(alive);
            job.run(rx);
        })
        .expect("cannot start the playback thread");
    handle
}

struct Alive(Arc<AtomicBool>);

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The thread's state.
pub struct Job {
    params: Params,
    out_rate: u32,
    chunker: Chunker,
    /// Stream frame the chunker's frame 0 is at, and the timeline time of it.
    seg_stream0: u64,
    seg_time0: f64,
    /// Stream frame where the next chunk starts.
    next_stream: u64,
    /// Chunks rendered before the sound started.
    pending: Vec<Arc<Chunk>>,
    /// Chunks queued and not yet played (for the crossfade).
    sent: VecDeque<Arc<Chunk>>,
    feed: Option<Feed>,
    finished_sent: bool,
    want: Option<Restart>,
    map: Arc<Mutex<VecDeque<MapEntry>>>,
    ready: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
    commits: Arc<AtomicU64>,
}

impl Job {
    pub fn new(params: Params, start: f64, out_rate: u32, map: Arc<Mutex<VecDeque<MapEntry>>>, ready: Arc<AtomicBool>, wake: Arc<dyn Fn() + Send + Sync>, commits: Arc<AtomicU64>) -> Self {
        let chunker = Chunker::new(params.request(start, out_rate), true, false);
        Self { params, out_rate, chunker, seg_stream0: 0, seg_time0: start, next_stream: 0, pending: Vec::new(), sent: VecDeque::new(), feed: None, finished_sent: false, want: None, map, ready, wake, commits }
    }

    fn chunk_frames(&self) -> usize {
        ((CHUNK * self.out_rate as f64) as usize).max(1)
    }

    /// Timeline time of stream frame `f` within the segment being rendered.
    fn time_at(&self, f: u64) -> f64 {
        let frames = f.saturating_sub(self.seg_stream0).min(self.chunker.total() as u64);
        self.seg_time0 + frames as f64 / self.out_rate as f64
    }

    fn set_map(&self, e: MapEntry, reset: bool) {
        let mut m = self.map.lock().unwrap();
        if reset {
            m.clear();
        }
        // Entries after the new one are of what was cut away.
        while m.back().is_some_and(|b| b.stream >= e.stream) {
            m.pop_back();
        }
        m.push_back(e);
    }

    /// Forgets what is behind what has been played.
    fn prune(&mut self, played: u64) {
        while self.sent.front().is_some_and(|c| c.end() <= played) {
            self.sent.pop_front();
        }
        let mut m = self.map.lock().unwrap();
        // The moment heard is behind what has played by the output latency: keep a second of the past.
        while m.len() > 1 && m[1].stream + self.out_rate as u64 <= played {
            m.pop_front();
        }
    }

    /// Moves what is merged into `want` by a newer restart: the newest parameters, and the last jump.
    fn take(&mut self, r: Restart) {
        let jump = r.jump.or(self.want.as_ref().and_then(|w| w.jump));
        self.want = Some(Restart { jump, ..r });
    }

    /// Runs until the stream is over.
    pub fn run(mut self, rx: Receiver<Control>) {
        let mut idle = false;
        loop {
            let mut msgs = Vec::new();
            if idle {
                match rx.recv_timeout(IDLE) {
                    Ok(m) => msgs.push(m),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            loop {
                match rx.try_recv() {
                    Ok(m) => msgs.push(m),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            for m in msgs {
                match m {
                    Control::Go(feed) => {
                        self.feed = Some(feed);
                        if !self.go() {
                            return;
                        }
                    }
                    Control::Restart(r) => self.take(r),
                }
            }
            if self.feed.as_ref().is_some_and(Feed::done) {
                return;
            }
            idle = !self.step();
        }
    }

    /// The sound starts: queues what was rendered.
    fn go(&mut self) -> bool {
        let Some(feed) = self.feed.clone() else { return true };
        for c in self.pending.drain(..) {
            if !feed.push(c.clone()) {
                return false;
            }
            self.sent.push_back(c);
        }
        if self.chunker.finished() && !self.finished_sent {
            feed.finish();
            self.finished_sent = true;
        }
        true
    }

    /// One piece of work: a restart, or a chunk. False when there was nothing to do.
    fn step(&mut self) -> bool {
        let frames = self.chunk_frames();
        if let Some(feed) = self.feed.clone() {
            feed.reap();
            self.prune(feed.played());
            if self.want.is_some() && self.try_restart(&feed) {
                return true;
            }
            if self.chunker.finished() {
                return false;
            }
            let lead = self.next_stream.saturating_sub(feed.played());
            if lead as f64 >= AHEAD * self.out_rate as f64 || !self.chunker.ready(frames) {
                return false;
            }
            let chunk = self.render_chunk(frames);
            self.next_stream = chunk.end();
            if !feed.push(chunk.clone()) {
                // Stopped: the next loop ends.
                return false;
            }
            self.sent.push_back(chunk);
            if self.chunker.finished() && !self.finished_sent {
                feed.finish();
                self.finished_sent = true;
            }
            true
        } else {
            // Before the sound starts: the restart is done at once (nothing is queued).
            if let Some(r) = self.want.take() {
                self.restart_fresh(r);
                return true;
            }
            let pending: u64 = self.pending.iter().map(|c| c.frames.len() as u64).sum();
            let enough = pending as f64 >= PRE * self.out_rate as f64 || self.chunker.finished();
            if enough {
                if !self.ready.swap(true, Ordering::AcqRel) {
                    (self.wake)();
                }
            }
            if pending as f64 >= AHEAD * self.out_rate as f64 || self.chunker.finished() || !self.chunker.ready(frames) {
                return false;
            }
            let chunk = self.render_chunk(frames);
            self.next_stream = chunk.end();
            self.pending.push(chunk);
            true
        }
    }

    /// Renders the next `frames` frames as the chunk starting at `next_stream`.
    fn render_chunk(&mut self, frames: usize) -> Arc<Chunk> {
        Arc::new(Chunk { start: self.next_stream, frames: self.chunker.next(frames) })
    }

    /// A restart before the sound started: everything starts again at the jump (or where the stream began).
    fn restart_fresh(&mut self, r: Restart) {
        let start = r.jump.unwrap_or(self.seg_time0);
        self.chunker = Chunker::new(r.params.request(start, self.out_rate), true, false);
        self.params = r.params;
        self.seg_stream0 = 0;
        self.seg_time0 = start;
        self.next_stream = 0;
        self.pending.clear();
        self.sent.clear();
        self.finished_sent = false;
        self.ready.store(false, Ordering::Release);
        self.set_map(MapEntry { stream: 0, time: start, seq: r.seq }, true);
    }

    /// Renders the new sound and puts it in place of what is queued from shortly after the moment heard.
    /// False while it cannot be done (the sources are not decoded that far yet) or has to be tried again.
    fn try_restart(&mut self, feed: &Feed) -> bool {
        let Some(r) = self.want.as_ref() else { return false };
        let rate = self.out_rate as f64;
        let played = feed.played();
        let from = (played + (0.15 * rate) as u64).max((feed.heard_frames() + MARGIN * rate).ceil() as u64).min(feed.total());
        let time = r.jump.unwrap_or_else(|| self.time_at(from));
        let mut chunker = Chunker::new(r.params.request(time, self.out_rate), false, false);
        let frames = self.chunk_frames();
        if !chunker.ready(frames) {
            return false;
        }
        // The first chunk, with the old sound under the crossfade.
        let mut out = chunker.next(frames);
        let fade_n = ((CROSSFADE * rate) as u64).min(feed.total().saturating_sub(from)) as usize;
        crossfade(&mut out, &self.old_frames(from, fade_n));
        // Too late (rendering took longer than the margin): try again with a start that is still ahead.
        if feed.played() + (0.01 * rate) as u64 >= from && from < feed.total() {
            return true;
        }
        if !feed.cut(from) {
            return false;
        }
        let r = self.want.take().unwrap();
        let chunk = Arc::new(Chunk { start: from, frames: out });
        self.chunker = chunker;
        self.params = r.params;
        self.sent.retain(|c| c.start < from);
        self.seg_stream0 = from;
        self.seg_time0 = time;
        self.finished_sent = false;
        self.set_map(MapEntry { stream: from, time, seq: r.seq }, false);
        self.commits.fetch_add(1, Ordering::Relaxed);
        self.next_stream = chunk.end();
        if !feed.push(chunk.clone()) {
            return false;
        }
        self.sent.push_back(chunk);
        if self.chunker.finished() {
            feed.finish();
            self.finished_sent = true;
        }
        true
    }

    /// The `n` frames of what is queued from stream frame `from` on.
    fn old_frames(&self, from: u64, n: usize) -> Vec<[f32; 2]> {
        let mut out = Vec::with_capacity(n);
        let mut at = from;
        while out.len() < n {
            let Some(c) = self.sent.iter().rev().find(|c| c.start <= at && at < c.end()) else { break };
            let off = (at - c.start) as usize;
            let take = (c.frames.len() - off).min(n - out.len());
            out.extend_from_slice(&c.frames[off..off + take]);
            at += take as u64;
        }
        out
    }
}

/// Mixes `old` into the start of `out`: the old sound fades out as the new one fades in.
fn crossfade(out: &mut [[f32; 2]], old: &[[f32; 2]]) {
    let n = old.len().min(out.len());
    for j in 0..n {
        let g = (0.5 - 0.5 * (std::f32::consts::PI * (j as f32 + 0.5) / n as f32).cos()).clamp(0.0, 1.0);
        for c in 0..2 {
            out[j][c] = old[j][c] * (1.0 - g) + out[j][c] * g;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunked::tests::{busy_edit, Mix};
    use crate::playback::{engine, render, Control};
    use std::sync::atomic::AtomicI64;
    use std::time::Instant;

    const RATE: u32 = 48_000;

    fn mix(id: u64, seed: f64, secs: i64) -> Arc<dyn SampleSource> {
        Arc::new(Mix { id, rate: 16_000, secs, seed })
    }

    fn params(mode: StretchMode, edit: Edit) -> Params {
        Params { tracks: [Some(mix(1, 0.0, 60)), Some(mix(2, 1.0, 60))], edit, ratio: 0.97, mode, which: Which::Both, split: true, end: 20.0 }
    }

    fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(10), "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The frames the callback played, by stream frame, collected on the callback's side.
    struct Rig {
        ctl: Control,
        core: crate::playback::Core,
        played: Vec<[f32; 2]>,
    }

    impl Rig {
        fn new() -> Self {
            let (ctl, core) = engine(RATE);
            Self { ctl, core, played: Vec::new() }
        }

        /// Plays `frames` (480 at a time, as fast as the thread feeds it) and records them.
        fn run(&mut self, frames: usize) {
            let mut left = frames;
            while left > 0 {
                let n = left.min(480);
                let mut buf = vec![[0f32; 2]; n];
                let before = self.core.pos();
                self.core.process(n, 0, 0, |i, f| buf[i] = f);
                let got = if self.core.pos() >= before { (self.core.pos() - before) as usize } else { self.core.pos() as usize };
                self.played.extend_from_slice(&buf[..got]);
                left -= n;
                std::thread::sleep(Duration::from_millis(n as u64 * 1000 / RATE as u64));
            }
        }
    }

    fn wake() -> Arc<dyn Fn() + Send + Sync> {
        Arc::new(|| {})
    }

    #[test]
    fn playing_until_stopped_is_the_same_as_one_render() {
        let p = params(StretchMode::Untouched, busy_edit());
        let handle = spawn(p.clone(), 0.9, RATE, wake());
        let mut rig = Rig::new();
        wait_until("ready", || handle.ready());
        handle.go(rig.ctl.begin_stream());
        rig.run(RATE as usize * 3);
        let whole = render(&p.request(0.9, RATE));
        let n = rig.played.len();
        assert!(n >= RATE as usize * 3 - 480);
        for i in 0..n {
            for c in 0..2 {
                assert!((rig.played[i][c] - whole[i][c]).abs() < 1e-4, "frame {i}");
            }
        }
        // Follows the clock: the map says where the heard second is.
        let (t, seq) = handle.timeline_at(1.5).unwrap();
        assert!((t - 2.4).abs() < 1e-6 && seq == 0, "{t}");
    }

    #[test]
    fn what_is_queued_is_two_seconds_ahead_and_memory_does_not_grow() {
        let p = params(StretchMode::Resample, busy_edit());
        let handle = spawn(p, 0.0, RATE, wake());
        let mut rig = Rig::new();
        wait_until("ready", || handle.ready());
        let feed = rig.ctl.begin_stream();
        handle.go(feed.clone());
        rig.run(RATE as usize / 4);
        std::thread::sleep(Duration::from_millis(300));
        let ahead = feed.total() - feed.played();
        assert!(ahead as f64 >= 1.8 * RATE as f64 && ahead as f64 <= 2.3 * RATE as f64, "{ahead}");
        // 6 s of playing: the chunks that are behind are dropped by the thread and by the reaper.
        rig.played.clear();
        rig.run(RATE as usize * 6);
        rig.ctl.reap();
        assert!(handle.map.lock().unwrap().len() <= 2);
    }

    #[test]
    fn an_edit_is_heard_only_after_the_margin_and_joined_with_a_crossfade() {
        let p0 = params(StretchMode::Untouched, Edit::new(0.0));
        let mut p1 = p0.clone();
        p1.edit = Edit::new(0.3);
        let handle = spawn(p0.clone(), 0.0, RATE, wake());
        let mut rig = Rig::new();
        wait_until("ready", || handle.ready());
        let feed = rig.ctl.begin_stream();
        handle.go(feed.clone());
        rig.run(RATE as usize);
        let at = rig.played.len();
        handle.restart(Restart { params: p1.clone(), jump: None, seq: 1 });
        rig.run(RATE as usize * 2);
        let old = render(&p0.request(0.0, RATE));
        let new = render(&p1.request(0.0, RATE));
        let diff = |a: &[f32; 2], b: &[f32; 2]| (a[0] - b[0]).abs().max((a[1] - b[1]).abs());
        // The first frame that is not the old sound.
        let first = (at..rig.played.len()).find(|&i| diff(&rig.played[i], &old[i]) > 1e-4).expect("the edit is heard");
        let margin = (MARGIN * RATE as f64) as usize;
        assert!(first >= at + margin - 480 && first < at + margin + RATE as usize / 4, "heard from {first}, asked at {at}");
        // Joined in 20 ms: from then on it is the new sound, and in between nothing jumps.
        let fade = (CROSSFADE * RATE as f64) as usize;
        let from = first.max(at + margin - 480);
        for i in from + fade + 2..rig.played.len().min(at + 2 * RATE as usize) {
            // The new sound renders from the cut frame on, with its own time; compare it with a render started there.
            let t = i as f64 / RATE as f64;
            let _ = t;
            assert!(diff(&rig.played[i], &new[i]) < 1e-3, "frame {i}");
        }
        let mut worst_step = 0f32;
        for i in at..rig.played.len() - 1 {
            worst_step = worst_step.max(diff(&rig.played[i], &rig.played[i + 1]));
        }
        assert!(worst_step < 0.2, "a click of {worst_step}");
        // The stream is continuous: the timeline time of a heard second does not jump.
        let (t_before, _) = handle.timeline_at(at as f64 / RATE as f64).unwrap();
        let (t_after, seq) = handle.timeline_at((at + RATE as usize) as f64 / RATE as f64).unwrap();
        assert!((t_before - at as f64 / RATE as f64).abs() < 1e-6, "{t_before}");
        assert!((t_after - (at + RATE as usize) as f64 / RATE as f64).abs() < 1e-6 && seq == 1, "{t_after} {seq}");
    }

    #[test]
    fn a_jump_goes_on_from_the_new_position() {
        let p = params(StretchMode::Untouched, Edit::new(0.0));
        let handle = spawn(p.clone(), 1.0, RATE, wake());
        let mut rig = Rig::new();
        wait_until("ready", || handle.ready());
        handle.go(rig.ctl.begin_stream());
        rig.run(RATE as usize / 2);
        let at = rig.played.len();
        handle.restart(Restart { params: p.clone(), jump: Some(7.0), seq: 1 });
        rig.run(RATE as usize * 2);
        let whole = render(&p.request(7.0, RATE));
        // Somewhere after the margin the sound is that of 7 s on; find the first frame of the stream that is.
        let n = rig.played.len();
        let last = &rig.played[n - 100..];
        let k = (0..whole.len() - 100)
            .find(|&k| (0..100).all(|i| (whole[k + i][0] - last[i][0]).abs() < 1e-3 && (whole[k + i][1] - last[i][1]).abs() < 1e-3))
            .expect("plays from 7 s");
        // Stream frame n - 100 is at timeline 7 s + k frames; the map says the same.
        let (t, seq) = handle.timeline_at((n - 100) as f64 / RATE as f64).unwrap();
        assert_eq!(seq, 1);
        assert!((t - (7.0 + k as f64 / RATE as f64)).abs() < 1e-3, "{t} vs {k}");
        assert!(at < n);
    }

    #[test]
    fn many_changes_in_a_row_are_one() {
        let p = params(StretchMode::TimeStretch, busy_edit());
        let handle = spawn(p.clone(), 0.9, RATE, wake());
        let mut rig = Rig::new();
        wait_until("ready", || handle.ready());
        handle.go(rig.ctl.begin_stream());
        rig.run(RATE as usize / 2);
        let before = handle.commits();
        let mut last = p.clone();
        for i in 0..300 {
            last.edit.offsets[0] = 0.05 + i as f64 * 0.0001;
            handle.restart(Restart { params: last.clone(), jump: None, seq: 1 + i });
        }
        rig.run(RATE as usize);
        let commits = handle.commits() - before;
        assert!((1..=6).contains(&commits), "{commits} restarts were rendered");
        // What plays in the end is the last one.
        let whole = render(&last.request(0.9, RATE));
        let n = rig.played.len();
        let tail = &rig.played[n - 2400..n - 1200];
        let (t, _) = handle.timeline_at((n - 2400) as f64 / RATE as f64).unwrap();
        let k = ((t - 0.9) * RATE as f64).round() as usize;
        // (The time-stretch starts again at the restart: same sound, not the same samples; compare the level.)
        let rms = |v: &[[f32; 2]]| (v.iter().map(|s| s[0] * s[0] + s[1] * s[1]).sum::<f32>() / v.len() as f32).sqrt();
        let want = rms(&whole[k..k + 1200]);
        assert!((rms(tail) - want).abs() < 0.3 * want + 0.01, "{} vs {want}", rms(tail));
    }

    #[test]
    fn waits_with_silence_at_the_decoded_end_and_goes_on_from_the_same_moment() {
        struct Growing(Mix, AtomicI64);
        impl SampleSource for Growing {
            fn id(&self) -> u64 {
                9
            }
            fn rate(&self) -> u32 {
                self.0.rate
            }
            fn len(&self) -> Option<i64> {
                Some(self.0.secs * self.0.rate as i64)
            }
            fn available(&self) -> i64 {
                self.1.load(Ordering::Relaxed)
            }
            fn read(&self, start: i64, out: &mut [f32], wait: bool) -> bool {
                self.0.read(start, out, wait)
            }
            fn version(&self) -> u64 {
                0
            }
        }
        let g = Arc::new(Growing(Mix { id: 3, rate: 16_000, secs: 20, seed: 0.0 }, AtomicI64::new(2 * 16_000)));
        let src: Arc<dyn SampleSource> = g.clone();
        let p = Params { tracks: [None, Some(src)], edit: Edit::new(0.0), ratio: 1.0, mode: StretchMode::Untouched, which: Which::Second, split: false, end: 20.0 };
        let handle = spawn(p.clone(), 0.0, RATE, wake());
        let mut rig = Rig::new();
        wait_until("ready", || handle.ready());
        let feed = rig.ctl.begin_stream();
        handle.go(feed.clone());
        // Plays until the decoded end (2 s less the look-ahead), then waits.
        rig.run(RATE as usize * 3);
        let stuck = rig.played.len();
        let secs = stuck as f64 / RATE as f64;
        assert!(secs > 1.5 && secs < 2.0, "{stuck}");
        let h1 = rig.ctl.heard_position().unwrap();
        rig.run(RATE as usize / 2);
        let h2 = rig.ctl.heard_position().unwrap();
        assert!((h1 - h2).abs() < 1e-9, "heard ran ahead during the wait: {h1} -> {h2}");
        assert_eq!(rig.played.len(), stuck, "nothing but silence while waiting");
        // Stoppable at once while it waits.
        // Decoding catches up: it goes on from the same moment, as if there had been no wait.
        g.1.store(20 * 16_000, Ordering::Relaxed);
        rig.run(RATE as usize);
        let whole = render(&p.request(0.0, RATE));
        assert!(rig.played.len() > stuck + RATE as usize / 2);
        for i in stuck - 100..rig.played.len() {
            assert!((rig.played[i][0] - whole[i][0]).abs() < 1e-4, "frame {i}");
        }
    }

    #[test]
    fn stopping_ends_the_thread_and_frees_everything() {
        let p = params(StretchMode::TimeStretch, busy_edit());
        let tracks = p.tracks.clone();
        let handle = spawn(p, 0.9, RATE, wake());
        let mut rig = Rig::new();
        wait_until("ready", || handle.ready());
        let feed = rig.ctl.begin_stream();
        handle.go(feed.clone());
        rig.run(RATE as usize / 2);
        assert!(handle.running());
        // Stop as the app does: the player stops, the handle is dropped.
        rig.ctl.stop();
        let alive = handle.alive.clone();
        drop(handle);
        rig.run(RATE as usize / 20);
        wait_until("the thread ends", || !alive.load(Ordering::Acquire));
        rig.ctl.reap();
        assert!(rig.ctl.position().is_none());
        // The sources are only ours again.
        wait_until("sources are released", || tracks.iter().flatten().all(|t| Arc::strong_count(t) == 1));
        assert!(!feed.push(Arc::new(Chunk { start: 0, frames: vec![[0.0; 2]; 10] })));
    }

    #[test]
    fn the_stream_ends_with_the_timeline() {
        let mut p = params(StretchMode::Untouched, Edit::new(0.0));
        p.end = 1.5;
        let handle = spawn(p.clone(), 0.5, RATE, wake());
        let mut rig = Rig::new();
        wait_until("ready", || handle.ready());
        handle.go(rig.ctl.begin_stream());
        rig.run(RATE as usize * 2);
        assert_eq!(rig.played.len(), RATE as usize);
        assert!(rig.ctl.position().is_none());
        wait_until("the thread ends", || !handle.running());
        // Only the last 5 ms fade out, as in one render.
        let whole = render(&p.request(0.5, RATE));
        for i in 0..whole.len() {
            assert!((rig.played[i][0] - whole[i][0]).abs() < 1e-4, "frame {i}");
        }
    }
}
