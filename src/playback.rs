//! Playback, as in compare2: P plays only the second track, O both tracks
//! mixed, L the original on the left and the second track on the right (the
//! second track delayed and stretched as shown), Shift+P only the original. The original is heard with the
//! edit's gain and compressor (`Edit::original_fx`), as are the gaps filled from it.

use crate::config::StretchMode;
use crate::cut::{Edit, Voice};
use crate::drc::GainCurve;
use crate::i18n::{tr, trf};
use crate::source::SampleSource;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, Sender};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// An opening of the device that takes longer than this is told about (see [`SoundWait::slow`]).
pub const SLOW_OPEN: Duration = Duration::from_millis(500);

/// Default playback length in seconds.
pub const DEFAULT_SECONDS: f64 = 5.0;

/// Time-stretch of a repeat copy: how much of the second track before and after the copy's audible part is
/// stretched along (the first half window of a stretch is not at full level, so it must stay unheard).
pub(crate) const STRETCH_PRE: f64 = 0.05;
pub(crate) const STRETCH_POST: f64 = 0.02;


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Which {
    Both,
    Original,
    Second,
}

#[derive(Clone)]
pub struct Request {
    pub tracks: [Option<Arc<dyn SampleSource>>; 2],
    /// Position on the original, seconds.
    pub start: f64,
    pub seconds: f64,
    pub out_rate: u32,
    pub which: Which,
    /// The segments of the second track (and the copies of repeat gaps): segment `k` is read at `(t + offsets[k]) * ratio` (`t + offsets[k]` when untouched).
    pub edit: Edit,
    pub ratio: f64,
    pub mode: StretchMode,
    /// Both tracks: original left, second right (true, like compare2) or both mixed in the middle.
    pub split: bool,
}

/// How a voice of the second track is time-corrected with the stretcher (WSOLA): Time-stretch always, Resample and
/// Untouched when the edit has a pitch shift (the pitch is changed by reading faster or slower, and the stretcher
/// brings the timing back).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Plan {
    /// Seconds of the source heard per second, the timing of the mode (`ratio`, or 1 when untouched).
    pub speed: f64,
    /// The factor the frequencies of the source are multiplied by in what is heard.
    pub pitch: f64,
}

impl Request {
    /// The stretch the second track's voices get, `None` when they are only resampled.
    pub(crate) fn plan(&self) -> Option<Plan> {
        let p = crate::pitch::applied_factor(self.mode, self.edit.pitch_cents);
        match self.mode {
            StretchMode::TimeStretch => Some(Plan { speed: self.ratio, pitch: 1.0 }),
            _ if p == 1.0 => None,
            StretchMode::Resample => Some(Plan { speed: self.ratio, pitch: self.ratio * p }),
            StretchMode::Untouched => Some(Plan { speed: 1.0, pitch: p }),
        }
    }
}

/// Where a stretched voice reads and how it is resampled afterwards (see [`stretch_geometry`]).
pub(crate) struct StretchGeometry {
    /// Source frame of the first input sample, and the number of input samples.
    pub first: i64,
    pub len_in: usize,
    /// Length of the stretched signal, at the source's rate.
    pub len_out: usize,
    /// Position of output sample 0 in the stretched signal, and the step per output sample.
    pub x0: f64,
    pub step: f64,
}

/// The geometry of the stretch of `seconds` of the output from `t0` (the start in the source's own time before
/// `plan.speed`): the input is `speed` source seconds per output second, stretched by `speed / pitch` so that
/// reading it `pitch` times faster gives the timing of the mode with the pitch of the plan.
pub(crate) fn stretch_geometry(plan: Plan, t0: f64, seconds: f64, rate: u32, out_rate: u32) -> StretchGeometry {
    let len_out = (seconds * rate as f64 * plan.pitch).round() as usize + 8;
    let len_in = (len_out as f64 * (plan.speed / plan.pitch)).round() as usize;
    let first = (t0 * plan.speed * rate as f64).floor() as i64;
    let frac = t0 * plan.speed * rate as f64 - first as f64;
    StretchGeometry { first, len_in, len_out, x0: frac / (plan.speed / plan.pitch), step: rate as f64 / out_rate as f64 * plan.pitch }
}

/// Stereo frames at `out_rate`.
pub fn render(req: &Request) -> Vec<[f32; 2]> {
    let n = (req.seconds * req.out_rate as f64).round().max(1.0) as usize;
    let want = |i: usize| match req.which {
        Which::Both => true,
        Which::Original => i == 0,
        Which::Second => i == 1,
    };
    let mut mono: [Option<Vec<f32>>; 2] = [None, None];
    // The original is also needed for the fills of gaps, when the second track is played.
    let fill_heard = want(1) && req.tracks[1].is_some() && req.edit.fill_audible(req.start, req.start + req.seconds);
    let mut orig: Option<Vec<f32>> = None;
    if let Some(src) = req.tracks[0].as_ref().filter(|_| want(0) || fill_heard) {
        orig = Some(read_resampled(src.as_ref(), req.start, 1.0, n, req.out_rate));
    }
    if want(0) {
        mono[0] = if fill_heard { orig.clone() } else { orig.take() };
    }
    // The gain of the original's gain and compressor, one curve for both uses: the original heard directly and its
    // fills. The compressor runs over the original's mixdown from the pre-roll before the start (it catches up on
    // the first sample that needs it), so its state has settled by the time anything is heard.
    let fx = req.edit.original_fx;
    let direct_fx = want(0) && !fx.is_neutral() && mono[0].is_some();
    let fills: Vec<f32> = if fill_heard && orig.is_some() { (0..n).map(|i| req.edit.fill_gain(req.start + i as f64 / req.out_rate as f64)).collect() } else { Vec::new() };
    let mut gains: Vec<f32> = Vec::new();
    if let Some(mix) = req.tracks[0].as_ref().filter(|_| direct_fx || fills.iter().any(|f| *f > 0.0)) {
        let mut curve = GainCurve::new(mix.clone(), &fx, GainCurve::preroll_sample(mix.rate(), req.start, &fx));
        gains = (0..n)
            .map(|i| if direct_fx || fills.get(i).is_some_and(|f| *f > 0.0) { curve.gain_at(req.start + i as f64 / req.out_rate as f64) } else { 1.0 })
            .collect();
        if direct_fx {
            if let Some(m) = mono[0].as_mut() {
                for (v, g) in m.iter_mut().zip(&gains) {
                    *v *= g;
                }
            }
        }
    }
    if let Some(src) = req.tracks[1].as_ref().filter(|_| want(1)) {
        // Every voice (segment or repeat copy) that is audible somewhere in this stretch, with its gain at each
        // sample; each is computed only over the part of the buffer where it can be heard.
        let mut sum = vec![0f32; n];
        let rate = req.out_rate as f64;
        let plan = req.plan();
        for voice in req.edit.voices_in(req.start, req.start + req.seconds) {
            let (lo, hi) = req.edit.voice_range(voice);
            // The time-stretch of a copy runs over its own part of the buffer, with room before and after for
            // the stretch to settle (the other voices need no more than a few samples for the resampler).
            let (pre, post) = match (plan, voice) {
                (Some(_), Voice::Repeat { .. }) => (STRETCH_PRE, STRETCH_POST),
                _ => (0.0, 0.0),
            };
            let from = (((lo - req.start - pre) * rate).floor() - 2.0).clamp(0.0, n as f64) as usize;
            let to = (((hi - req.start + post) * rate).ceil() + 3.0).clamp(0.0, n as f64) as usize;
            if from >= to {
                continue;
            }
            // The time-stretch of the segments stays over the whole buffer, as it always was.
            let partial = plan.is_none() || matches!(voice, Voice::Repeat { .. });
            let part = if partial { from..to } else { 0..n };
            let whole = part == (0..n);
            let buf = render_second(req, src.as_ref(), req.edit.voice_offset(voice), part.clone(), whole);
            // Where the voice has no gain it is not heard, so only its audible part is added.
            for i in from..to {
                let g = req.edit.voice_gain(voice, req.start + i as f64 / rate);
                sum[i] += buf[i - part.start] * g as f32;
            }
        }
        if let Some(orig) = orig.as_ref().filter(|_| fill_heard) {
            for (i, (o, v)) in sum.iter_mut().zip(orig).enumerate() {
                if fills[i] > 0.0 {
                    *o += v * fills[i] * gains[i];
                }
            }
        }
        mono[1] = Some(sum);
    }
    let fade = ((0.005 * req.out_rate as f64) as usize).min(n / 2).max(1);
    let ramp = |i: usize| -> f32 {
        let d = i.min(n - 1 - i);
        if d >= fade { 1.0 } else { (d as f32 + 0.5) / fade as f32 }
    };
    let get = |k: usize, i: usize| mono[k].as_ref().map_or(0.0, |v| v[i]);
    (0..n)
        .map(|i| {
            let g = ramp(i);
            let (l, r) = match req.which {
                Which::Both if req.split => (get(0, i), get(1, i)),
                Which::Both => {
                    let m = 0.5 * (get(0, i) + get(1, i));
                    (m, m)
                }
                Which::Original => (get(0, i), get(0, i)),
                Which::Second => (get(1, i), get(1, i)),
            };
            [(l * g).clamp(-1.0, 1.0), (r * g).clamp(-1.0, 1.0)]
        })
        .collect()
}

/// The second track read with one offset, as the mono samples `part` of the buffer at `out_rate`. A stretched voice
/// (see [`Plan`]) is stretched over the part on its own unless `whole` (the part is the whole buffer).
pub(crate) fn render_second(req: &Request, src: &dyn SampleSource, offset: f64, part: std::ops::Range<usize>, whole: bool) -> Vec<f32> {
    let t0 = req.start + offset;
    let Some(plan) = req.plan() else {
        return match req.mode {
            StretchMode::Resample => read_resampled_part(src, t0 * req.ratio, req.ratio, part, req.out_rate),
            _ => read_resampled_part(src, t0, 1.0, part, req.out_rate),
        };
    };
    // Read at the source's rate, stretch to the output length, then resample (by the pitch of the plan).
    let (t0, seconds) = if whole { (t0, req.seconds) } else { (t0 + part.start as f64 / req.out_rate as f64, part.len() as f64 / req.out_rate as f64) };
    let n = part.len();
    let rate = src.rate();
    let g = stretch_geometry(plan, t0, seconds, rate, req.out_rate);
    let mut raw = vec![0f32; g.len_in.max(1)];
    src.read(g.first, &mut raw, true);
    let stretched = wsola(&raw, g.len_out, rate);
    resample(&stretched, g.x0, g.step, n)
}

/// `n` samples at `out_rate`, starting at `t0` seconds of `src` and advancing `speed` seconds of it per second.
fn read_resampled(src: &dyn SampleSource, t0: f64, speed: f64, n: usize, out_rate: u32) -> Vec<f32> {
    read_resampled_part(src, t0, speed, 0..n, out_rate)
}

/// The samples `part` of what `read_resampled` returns for `t0` and `speed` (the same values, reading only the
/// source frames they need).
pub(crate) fn read_resampled_part(src: &dyn SampleSource, t0: f64, speed: f64, part: std::ops::Range<usize>, out_rate: u32) -> Vec<f32> {
    let rate = src.rate() as f64;
    let pos = t0 * rate;
    let first = pos.floor() as i64 - 2;
    let step = speed * rate / out_rate as f64;
    let x0 = pos - first as f64;
    // The frames the interpolation reads: from 2 before the first sample's position to 3 after the last one's.
    let shift = ((x0 + part.start as f64 * step).floor() as i64 - 2).max(0);
    let last = (x0 + part.end.max(1).saturating_sub(1) as f64 * step).floor() as i64;
    let mut raw = vec![0f32; (last - shift + 4).max(1) as usize];
    src.read(first + shift, &mut raw, true);
    resample_part(&raw, x0, step, part, shift)
}

/// Catmull-Rom interpolation of `raw` at `x0 + i * step` for `i` in `0..n`.
fn resample(raw: &[f32], x0: f64, step: f64, n: usize) -> Vec<f32> {
    resample_part(raw, x0, step, 0..n, 0)
}

/// Like `resample` for the samples `part` only, with `raw` starting `shift` frames into the signal.
pub(crate) fn resample_part(raw: &[f32], x0: f64, step: f64, part: std::ops::Range<usize>, shift: i64) -> Vec<f32> {
    let at = |i: i64| -> f32 { if i >= 0 && (i as usize) < raw.len() { raw[i as usize] } else { 0.0 } };
    part.map(|i| {
        let x = x0 + i as f64 * step - shift as f64;
        let k = x.floor() as i64;
        let t = (x - k as f64) as f32;
        let (p0, p1, p2, p3) = (at(k - 1), at(k), at(k + 1), at(k + 2));
        p1 + 0.5 * t * (p2 - p0 + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)))
    })
    .collect()
}

/// Time-stretch without pitch change (WSOLA): `input` becomes `out_len` samples long.
pub fn wsola(input: &[f32], out_len: usize, rate: u32) -> Vec<f32> {
    let w = ((0.04 * rate as f64) as usize / 2 * 2).max(16);
    let hs = w / 2;
    let tol = (0.01 * rate as f64) as i64;
    // Coarser search at high rates: the waveform is oversampled for this purpose.
    let stride = if rate > 24_000 { 2 } else { 1 };
    let win: Vec<f32> = (0..w).map(|i| (std::f32::consts::PI * i as f32 / w as f32).sin().powi(2)).collect();
    let get = |i: i64| -> f32 { if i >= 0 && (i as usize) < input.len() { input[i as usize] } else { 0.0 } };
    let alpha = input.len() as f64 / out_len.max(1) as f64;
    let mut out = vec![0f32; out_len + 2 * w];
    let mut prev: Option<i64> = None;
    let mut k = 0usize;
    while k * hs < out_len + hs {
        let nominal = (k * hs) as f64 * alpha;
        let pos = match prev {
            None => nominal.round() as i64,
            Some(p) => {
                let natural = p + hs as i64;
                let centre = nominal.round() as i64;
                let mut best = (f32::MIN, centre);
                let mut d = -tol;
                while d <= tol {
                    let cand = centre + d;
                    let (mut dot, mut energy) = (0f32, 1e-9f32);
                    let mut i = 0;
                    while i < w {
                        let c = get(cand + i as i64);
                        dot += c * get(natural + i as i64);
                        energy += c * c;
                        i += stride * 2;
                    }
                    let score = dot / energy.sqrt();
                    if score > best.0 {
                        best = (score, cand);
                    }
                    d += stride as i64;
                }
                best.1
            }
        };
        for (i, wv) in win.iter().enumerate() {
            out[k * hs + i] += get(pos + i as i64) * wv;
        }
        prev = Some(pos);
        k += 1;
    }
    // The first half window only got one frame: its sum of windows is below 1.
    for (i, o) in out.iter_mut().take(hs).enumerate() {
        *o /= win[i].max(0.05);
    }
    out.truncate(out_len);
    out
}

/// A piece of the sound for the audio callback: `frames` are the frames `start..` of the stream (the frames
/// since the last `play` or `begin_stream`, counted in `u64`, so hours do not overflow anything).
pub struct Chunk {
    pub start: u64,
    pub frames: Vec<[f32; 2]>,
}

impl Chunk {
    pub fn end(&self) -> u64 {
        self.start + self.frames.len() as u64
    }
}

/// What the player's owner tells the audio callback (through a bounded channel the callback only reads with
/// `try_recv`, so it never blocks and the channel never allocates).
enum Cmd {
    /// A new stream: forget everything queued.
    Reset { sid: u64 },
    Push { sid: u64, chunk: Arc<Chunk> },
    /// Drops what is queued from stream frame `from` on (the pushes after it replace it).
    Cut { sid: u64, from: u64 },
    /// No more chunks come: the stream ends when the queue is empty.
    Finish { sid: u64 },
}

const CMD_CAPACITY: usize = 256;
const QUEUE_CAPACITY: usize = 64;

/// What the owner of the player sees: which stream is current, whether it can still get chunks and how much was
/// queued in all. Behind a mutex that only the owner and the threads feeding it take, never the audio callback.
#[derive(Clone, Copy, Default)]
struct State {
    sid: u64,
    open: bool,
    total: u64,
}

struct Shared {
    state: Mutex<State>,
    /// The id of the current stream, for the audio callback: a stream that was replaced or stopped goes silent
    /// even when its command did not fit in the queue.
    current: AtomicU64,
    /// Frames of the stream the audio callback has taken so far, and the stream it counted them for.
    played: AtomicU64,
    cb_gen: AtomicU64,
    /// Master volume as the bits of a linear `f32` gain; read by the audio callback, so changes act at once.
    volume: AtomicU32,
    /// What the last callback saw, for [`Player::heard_position`].
    timing: Mutex<Timing>,
    base: Instant,
    /// Callbacks that found the queue of an open stream empty after it had started (debug builds only).
    underruns: AtomicU64,
    /// Debug builds: the longest callback and the longest time between two callbacks, nanoseconds.
    #[cfg(debug_assertions)]
    max_cb_ns: AtomicU64,
    #[cfg(debug_assertions)]
    max_gap_ns: AtomicU64,
    /// Debug builds: upward steps of the output anchor of more than 2 ms (the device did not consume for a while),
    /// their number and sum (nanoseconds).
    #[cfg(debug_assertions)]
    dropouts: AtomicU64,
    #[cfg(debug_assertions)]
    dropout_ns: AtomicU64,
}

impl Shared {
    /// Frames played of stream `sid`.
    fn played_of(&self, sid: u64) -> u64 {
        if self.cb_gen.load(Ordering::Acquire) == sid { self.played.load(Ordering::Relaxed) } else { 0 }
    }

    /// The current stream and the frames played of it, while it is playing (or can still get data).
    fn active(&self) -> Option<(State, u64)> {
        let s = *self.state.lock().unwrap();
        if s.sid == 0 {
            return None;
        }
        let played = self.played_of(s.sid);
        (s.open || played < s.total).then_some((s, played))
    }

    /// Seconds of the stream being heard now (see `heard_seconds`).
    fn heard(&self, rate: u32) -> Option<f64> {
        let (s, _) = self.active()?;
        let t = *self.timing.lock().unwrap();
        if t.generation != s.sid {
            return Some(0.0);
        }
        let now = self.base.elapsed().as_nanos() as u64;
        Some(heard_seconds(t.start_pos, t.called_ns, t.latency_ns, now, rate, t.end_pos))
    }
}

/// What an audio callback saw: which stream, the stream frame its buffer started at and where the real sound in
/// it ended (frames of silence after an underrun do not count), when it was called and how long after the call
/// the first sample of its buffer is heard (the output latency), in nanoseconds since `Shared::base`.
#[derive(Clone, Copy, Default)]
struct Timing {
    generation: u64,
    start_pos: u64,
    end_pos: u64,
    called_ns: u64,
    latency_ns: u64,
}

/// Seconds heard at `now_ns`, given a callback at `called_ns` that started its buffer at stream frame
/// `start_pos` and whose first sample is heard `latency_ns` after it: the position the ears are at, interpolated
/// between callbacks and never past `cap` (the end of the sound the callback had, so a stream that ran dry stands
/// still).
fn heard_seconds(start_pos: u64, called_ns: u64, latency_ns: u64, now_ns: u64, rate: u32, cap: u64) -> f64 {
    let since = now_ns as f64 - called_ns as f64 - latency_ns as f64;
    let samples = start_pos as f64 + since * 1e-9 * rate as f64;
    samples.clamp(0.0, cap as f64) / rate as f64
}

/// The audio callback's side: the queue it plays from. Owns everything it touches, takes no lock that can wait
/// and frees nothing big (consumed chunks go back through `free_tx`).
pub(crate) struct Core {
    rx: Receiver<Cmd>,
    free_tx: Sender<Arc<Chunk>>,
    shared: Arc<Shared>,
    queue: VecDeque<Entry>,
    sid: u64,
    /// Next stream frame to play.
    pos: u64,
    finished: bool,
    #[cfg(debug_assertions)]
    rate: u32,
    #[cfg(debug_assertions)]
    anchor: Anchor,
}

/// Debug builds: follows `called + latency - start_pos / rate` (seconds), which is constant while the device
/// consumes what it is given at its rate; a step up is a time it did not.
#[cfg(debug_assertions)]
#[derive(Default)]
struct Anchor {
    sid: u64,
    last: Option<f64>,
}

#[cfg(debug_assertions)]
impl Anchor {
    /// Steps of the anchor above this are dropouts (seconds).
    const STEP: f64 = 0.002;

    /// A callback of stream `sid` that played real sound; `anchor` as above. The upward step, when it is one.
    fn note(&mut self, sid: u64, anchor: f64) -> Option<f64> {
        let last = if self.sid == sid { self.last } else { None };
        self.sid = sid;
        self.last = Some(anchor);
        last.map(|l| anchor - l).filter(|d| *d > Self::STEP)
    }

    /// A callback without sound (an underrun or nothing playing): the next one starts anew.
    fn reset(&mut self) {
        self.last = None;
    }
}

struct Entry {
    chunk: Arc<Chunk>,
    /// Where the chunk is played to (a `Cut` can end it early).
    end: u64,
}

impl Core {
    #[cfg(test)]
    pub(crate) fn pos(&self) -> u64 {
        self.pos
    }

    fn retire(&self, c: Arc<Chunk>) {
        // A full return channel drops it here (rare).
        let _ = self.free_tx.try_send(c);
    }

    /// Forgets the queue and goes on with stream `sid`, when it is newer than the one played.
    fn switch_to(&mut self, sid: u64) {
        if sid > self.sid {
            while let Some(e) = self.queue.pop_front() {
                self.retire(e.chunk);
            }
            self.sid = sid;
            self.pos = 0;
            self.finished = false;
        }
    }

    fn drain_commands(&mut self) {
        // The newest stream first: what is queued of an older one is not played, whatever commands got through.
        self.switch_to(self.shared.current.load(Ordering::Acquire));
        while let Ok(cmd) = self.rx.try_recv() {
            // A command of a newer stream than that (made meanwhile) starts it, also when its Reset was lost.
            match cmd {
                Cmd::Reset { sid } | Cmd::Push { sid, .. } | Cmd::Cut { sid, .. } | Cmd::Finish { sid } => self.switch_to(sid),
            }
            match cmd {
                Cmd::Reset { .. } => {}
                Cmd::Push { sid, chunk } if sid == self.sid => {
                    // Not before the end of what is queued; a queue full of chunks drops the new one.
                    if self.queue.len() < QUEUE_CAPACITY {
                        self.queue.push_back(Entry { end: chunk.end(), chunk });
                    } else {
                        self.retire(chunk);
                    }
                }
                Cmd::Cut { sid, from } if sid == self.sid => {
                    while self.queue.back().is_some_and(|e| e.chunk.start >= from) {
                        if let Some(e) = self.queue.pop_back() {
                            self.retire(e.chunk);
                        }
                    }
                    if let Some(e) = self.queue.back_mut() {
                        e.end = e.end.min(from);
                    }
                    self.finished = false;
                }
                Cmd::Finish { sid } if sid == self.sid => self.finished = true,
                Cmd::Push { chunk, .. } => self.retire(chunk),
                Cmd::Cut { .. } | Cmd::Finish { .. } => {}
            }
        }
    }

    /// Plays the next `n` frames: `put(i, frame)` is called for every one of them (silence when there is no
    /// sound). `called_ns` and `latency_ns` as in [`Timing`].
    pub(crate) fn process(&mut self, n: usize, called_ns: u64, latency_ns: u64, mut put: impl FnMut(usize, [f32; 2])) {
        self.drain_commands();
        let mut start_pos = self.pos;
        let mut written = 0;
        while written < n {
            let Some(e) = self.queue.front() else { break };
            if self.pos >= e.end {
                if let Some(e) = self.queue.pop_front() {
                    self.retire(e.chunk);
                }
                continue;
            }
            if self.pos < e.chunk.start {
                // Frames that were never sent: go on where the data is.
                self.pos = e.chunk.start;
                if written == 0 {
                    start_pos = self.pos;
                }
            }
            let off = (self.pos - e.chunk.start) as usize;
            let run = ((e.end - self.pos) as usize).min(n - written);
            for (j, f) in e.chunk.frames[off..off + run].iter().enumerate() {
                put(written + j, *f);
            }
            self.pos += run as u64;
            written += run;
        }
        for i in written..n {
            put(i, [0.0, 0.0]);
        }
        if written < n && !self.finished && start_pos > 0 && self.sid != 0 {
            let open = self.shared.state.lock().map(|s| s.open && s.sid == self.sid).unwrap_or(false);
            if open && cfg!(debug_assertions) {
                self.shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        #[cfg(debug_assertions)]
        if written == n && self.sid != 0 {
            let anchor = called_ns as f64 * 1e-9 + latency_ns as f64 * 1e-9 - start_pos as f64 / self.rate as f64;
            if let Some(step) = self.anchor.note(self.sid, anchor) {
                self.shared.dropouts.fetch_add(1, Ordering::Relaxed);
                self.shared.dropout_ns.fetch_add((step * 1e9) as u64, Ordering::Relaxed);
            }
        } else {
            self.anchor.reset();
        }
        self.shared.played.store(self.pos, Ordering::Relaxed);
        self.shared.cb_gen.store(self.sid, Ordering::Release);
        if let Ok(mut t) = self.shared.timing.try_lock() {
            *t = Timing { generation: self.sid, start_pos, end_pos: self.pos, called_ns, latency_ns };
        }
    }
}

/// The control side of the output (the audio device is behind it in [`Player`]; tests drive a [`Core`] directly).
pub struct Control {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    free_rx: Receiver<Arc<Chunk>>,
    rate: u32,
}

/// Makes the two sides of an output at `rate`.
pub(crate) fn engine(rate: u32) -> (Control, Core) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State::default()),
        current: AtomicU64::new(0),
        played: AtomicU64::new(0),
        cb_gen: AtomicU64::new(0),
        volume: AtomicU32::new(1.0f32.to_bits()),
        timing: Mutex::new(Timing::default()),
        base: Instant::now(),
        underruns: AtomicU64::new(0),
        #[cfg(debug_assertions)]
        max_cb_ns: AtomicU64::new(0),
        #[cfg(debug_assertions)]
        max_gap_ns: AtomicU64::new(0),
        #[cfg(debug_assertions)]
        dropouts: AtomicU64::new(0),
        #[cfg(debug_assertions)]
        dropout_ns: AtomicU64::new(0),
    });
    let (tx, rx) = crossbeam_channel::bounded(CMD_CAPACITY);
    let (free_tx, free_rx) = crossbeam_channel::bounded(CMD_CAPACITY);
    let core = Core { rx, free_tx, shared: shared.clone(), queue: VecDeque::with_capacity(QUEUE_CAPACITY), sid: 0, pos: 0, finished: false, #[cfg(debug_assertions)] rate, #[cfg(debug_assertions)] anchor: Anchor::default() };
    (Control { shared, tx, free_rx, rate }, core)
}

/// Where the sound goes while a stream is open: chunks of it, from any thread.
#[derive(Clone)]
pub struct Feed {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    free_rx: Receiver<Arc<Chunk>>,
    sid: u64,
    rate: u32,
}

impl Feed {
    /// Still the current stream (nothing else was played or stopped since).
    pub fn current(&self) -> bool {
        self.shared.state.lock().unwrap().sid == self.sid
    }

    /// Queues `chunk`, which must start where the queued sound ends. False when the stream is no longer current.
    pub fn push(&self, chunk: Arc<Chunk>) -> bool {
        {
            let mut s = self.shared.state.lock().unwrap();
            if s.sid != self.sid {
                return false;
            }
            s.total = chunk.end();
        }
        let _ = self.tx.send_timeout(Cmd::Push { sid: self.sid, chunk }, Duration::from_millis(200));
        self.reap();
        true
    }

    /// Drops the queued sound from stream frame `from` on (what is already played stays), so that the next push
    /// starts at `from`; reopens a finished stream.
    pub fn cut(&self, from: u64) -> bool {
        {
            let mut s = self.shared.state.lock().unwrap();
            if s.sid != self.sid {
                return false;
            }
            s.total = s.total.min(from);
            s.open = true;
        }
        let _ = self.tx.send_timeout(Cmd::Cut { sid: self.sid, from }, Duration::from_millis(200));
        true
    }

    /// No more chunks: the stream ends when what is queued has played.
    pub fn finish(&self) {
        {
            let mut s = self.shared.state.lock().unwrap();
            if s.sid != self.sid {
                return;
            }
            s.open = false;
        }
        let _ = self.tx.send_timeout(Cmd::Finish { sid: self.sid }, Duration::from_millis(200));
    }

    /// The end (stream frame) of what was queued.
    pub fn total(&self) -> u64 {
        self.shared.state.lock().unwrap().total
    }

    /// Frames the audio callback has taken so far.
    pub fn played(&self) -> u64 {
        self.shared.played_of(self.sid)
    }

    /// Frames being heard now (behind `played` by the output latency); 0 before the first callback.
    pub fn heard_frames(&self) -> f64 {
        if !self.current() {
            return 0.0;
        }
        self.shared.heard(self.rate).map_or(0.0, |s| s * self.rate as f64)
    }

    /// The stream is over (stopped, replaced, or finished and played out).
    pub fn done(&self) -> bool {
        let s = *self.shared.state.lock().unwrap();
        s.sid != self.sid || (!s.open && self.shared.played_of(self.sid) >= s.total)
    }

    /// Frees what the audio callback is done with.
    pub fn reap(&self) {
        while self.free_rx.try_recv().is_ok() {}
    }
}

impl Control {
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Never waits: it is called by the window's thread. The channel is only full when the device has stopped
    /// taking sound; false then.
    fn send(&self, cmd: Cmd) -> bool {
        self.tx.try_send(cmd).is_ok()
    }

    /// Frees what the audio callback is done with (the callback itself frees nothing big).
    pub fn reap(&self) {
        while self.free_rx.try_recv().is_ok() {}
    }

    fn new_stream(&self, open: bool, total: u64) -> u64 {
        self.reap();
        let mut s = self.shared.state.lock().unwrap();
        s.sid += 1;
        s.open = open;
        s.total = total;
        self.shared.current.store(s.sid, Ordering::Release);
        s.sid
    }

    /// Plays `frames` from the start, replacing what plays.
    pub fn play(&self, frames: Vec<[f32; 2]>) {
        let chunk = Arc::new(Chunk { start: 0, frames });
        let sid = self.new_stream(false, chunk.end());
        self.send(Cmd::Reset { sid });
        if !self.send(Cmd::Push { sid, chunk }) {
            // The sound is lost: nothing plays, instead of a stream that never ends.
            self.shared.state.lock().unwrap().total = 0;
        }
        self.send(Cmd::Finish { sid });
    }

    /// Starts an open stream (replacing what plays): the sound comes as chunks through the returned feed, until
    /// it calls `finish` or the stream is stopped.
    pub fn begin_stream(&self) -> Feed {
        let sid = self.new_stream(true, 0);
        self.send(Cmd::Reset { sid });
        Feed { shared: self.shared.clone(), tx: self.tx.clone(), free_rx: self.free_rx.clone(), sid, rate: self.rate }
    }

    /// Sets the master volume in dB (at most 0), effective at once, also while playing.
    pub fn set_volume_db(&self, db: f32) {
        let gain = if db.is_finite() { 10f32.powf(db.min(0.0) / 20.0) } else { 1.0 };
        self.shared.volume.store(gain.to_bits(), Ordering::Relaxed);
    }

    /// Sets the master gain to 0 (mute), effective at once; `set_volume_db` undoes it.
    pub fn set_silent(&self) {
        self.shared.volume.store(0f32.to_bits(), Ordering::Relaxed);
    }

    pub fn stop(&self) {
        let sid = self.new_stream(false, 0);
        self.send(Cmd::Reset { sid });
    }

    /// Seconds played so far, while playing.
    pub fn position(&self) -> Option<f64> {
        self.reap();
        self.shared.active().map(|(_, played)| played as f64 / self.rate as f64)
    }

    /// Seconds of the current `play` that are being heard now: [`Self::position`] minus what is still queued
    /// in the output (the latency the audio callback reports), advanced by the clock since that callback.
    /// Until the first callback after `play` it is 0. It stands still while the stream waits for sound (an
    /// underrun). `None` when nothing plays.
    pub fn heard_position(&self) -> Option<f64> {
        self.shared.heard(self.rate)
    }

    /// How long after an audio callback the first sample of its buffer is heard, as the latest callback reported
    /// it (zero before the first).
    pub fn latency(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(self.shared.timing.lock().unwrap().latency_ns)
    }

    /// Seconds since the output was made (debug builds: to date messages).
    #[cfg(debug_assertions)]
    pub fn clock(&self) -> f64 {
        self.shared.base.elapsed().as_secs_f64()
    }

    /// Debug builds: (longest callback, longest gap between callbacks) in milliseconds, since the last call.
    #[cfg(debug_assertions)]
    pub fn callback_times(&self) -> (f64, f64) {
        let cb = self.shared.max_cb_ns.swap(0, Ordering::Relaxed);
        let gap = self.shared.max_gap_ns.swap(0, Ordering::Relaxed);
        (cb as f64 / 1e6, gap as f64 / 1e6)
    }

    /// Debug builds: (number, total milliseconds) of the device's dropouts (see `Anchor`), since the last call.
    #[cfg(debug_assertions)]
    pub fn device_dropouts(&self) -> (u64, f64) {
        let n = self.shared.dropouts.swap(0, Ordering::Relaxed);
        let ns = self.shared.dropout_ns.swap(0, Ordering::Relaxed);
        (n, ns as f64 / 1e6)
    }

    /// Callbacks that ran dry while an open stream played (counted in debug builds only).
    #[cfg(debug_assertions)]
    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }
}

/// The audio output: one stream on the default device, kept open once used. The stream lives on the thread that
/// made it (it need not be `Send`, and opening or closing a device can take seconds); this is the control side,
/// and dropping it ends that thread without waiting.
pub struct Player {
    control: Control,
    /// Its end tells the stream's thread to close the device.
    _keep: Sender<()>,
}

impl std::ops::Deref for Player {
    type Target = Control;
    fn deref(&self) -> &Control {
        &self.control
    }
}

/// An output being opened.
pub struct Opening {
    rx: Receiver<Result<Player, String>>,
    since: Instant,
}

impl Opening {
    /// Runs `open` on a thread of its own, which then keeps what it made (the stream) until the [`Player`] is
    /// dropped. `wake` is called when the result is there.
    pub fn start<S>(open: impl FnOnce() -> Result<(Control, S), String> + Send + 'static, wake: impl FnOnce() + Send + 'static) -> Self {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let (keep, kept) = crossbeam_channel::bounded::<()>(0);
        let spawned = std::thread::Builder::new().name("audio output".into()).spawn(move || {
            let (result, stream) = match open() {
                Ok((control, stream)) => (Ok(Player { control, _keep: keep }), Some(stream)),
                Err(e) => (Err(e), None),
            };
            // Nobody waiting any more: the player is dropped here, and the stream with it.
            let _ = tx.send(result);
            // With both ends gone, a result nobody took is dropped too.
            drop(tx);
            wake();
            // Without a stream there is nothing to keep (and nobody to drop `keep`).
            if let Some(stream) = stream {
                let _ = kept.recv();
                drop(stream);
            }
        });
        // Without a thread the channel is closed, which `poll` reports.
        if let Err(e) = spawned {
            crate::console::log(trf!("audio output: {error}", error = e));
        }
        Self { rx, since: Instant::now() }
    }

    /// When the opening began.
    pub fn since(&self) -> Instant {
        self.since
    }

    /// The result, once it is there. Never waits.
    pub fn poll(&self) -> Option<Result<Player, String>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(crossbeam_channel::TryRecvError::Empty) => None,
            Err(crossbeam_channel::TryRecvError::Disconnected) => Some(Err(tr("no audio output device").to_owned())),
        }
    }
}

/// What a play key asked for while no device was open.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Wanted {
    /// P, O, L, Shift+P: what is heard, from the timeline time at the key press.
    Stretch { which: Which, start: f64 },
    /// Space: until stopped, from the position line.
    Continuous,
}

/// Whether to say that the device is slow (see [`SoundWait::slow`]).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Slow {
    No,
    /// Not yet: ask again after this time.
    Later(Duration),
    Say,
}

/// The device being opened, and the play that waits for it. The [`Player`] itself is kept by the caller.
#[derive(Default)]
pub struct SoundWait {
    opening: Option<Opening>,
    wanted: Option<Wanted>,
    /// The slowness of this opening has been said.
    told: bool,
}

impl SoundWait {
    /// Remembers `wanted` (instead of an earlier one); `open` begins to open a device when none is coming.
    pub fn request(&mut self, wanted: Wanted, open: impl FnOnce() -> Opening) {
        self.wanted = Some(wanted);
        if self.opening.is_none() {
            self.told = false;
            self.opening = Some(open());
        }
    }

    /// Stop: nothing starts by itself when the device is there. The opening goes on.
    pub fn forget(&mut self) {
        self.wanted = None;
    }

    /// A play waits for the device.
    pub fn waiting(&self) -> bool {
        self.wanted.is_some()
    }

    /// Takes in the output when it has arrived, with the play that still waits for it. `Some` once per opening.
    pub fn poll(&mut self) -> Option<Result<(Player, Option<Wanted>), String>> {
        let result = self.opening.as_ref()?.poll()?;
        self.opening = None;
        let wanted = self.wanted.take();
        Some(result.map(|p| (p, wanted)))
    }

    /// [`Slow::Say`] once per opening, when a play has waited [`SLOW_OPEN`] after the opening began.
    pub fn slow(&mut self, now: Instant) -> Slow {
        let Some(opening) = self.opening.as_ref().filter(|_| self.wanted.is_some() && !self.told) else { return Slow::No };
        let due = opening.since() + SLOW_OPEN;
        if now < due {
            return Slow::Later(due - now);
        }
        self.told = true;
        Slow::Say
    }
}

/// The output buffer asked for (seconds): the device runs dry when the main thread keeps the audio callback waiting
/// for longer than the buffer holds (the default of shared mode WASAPI is about 20 ms).
const BUFFER_SECONDS: f64 = 0.08;

/// The buffer size (frames) to ask for, given what the device reports. A range with room is respected; a single
/// size or none is what cpal makes up for software stacks (shared mode WASAPI takes any size), so the wish is used.
fn buffer_frames(rate: u32, reported: &cpal::SupportedBufferSize) -> u32 {
    let wish = (BUFFER_SECONDS * rate as f64).round() as u32;
    match reported {
        cpal::SupportedBufferSize::Range { min, max } if min < max => wish.clamp(*min, *max),
        _ => wish,
    }
}

impl Player {
    /// Opens the default device in the background.
    pub fn open(wake: impl FnOnce() + Send + 'static) -> Opening {
        Opening::start(Self::open_default, wake)
    }

    fn open_default() -> Result<(Control, cpal::Stream), String> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or(tr("no audio output device"))?;
        let config = device.default_output_config().map_err(|e| trf!("audio output: {error}", error = e))?;
        // On Windows a larger buffer first; the default when that cannot be opened.
        let sizes: &[Option<u32>] = if cfg!(windows) { &[Some(buffer_frames(config.sample_rate(), config.buffer_size())), None] } else { &[None] };
        let mut last = String::new();
        for size in sizes {
            match Self::open_with(&device, &config, *size) {
                Ok(p) => return Ok(p),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn open_with(device: &cpal::Device, config: &cpal::SupportedStreamConfig, size: Option<u32>) -> Result<(Control, cpal::Stream), String> {
        let rate = config.sample_rate();
        let (control, core) = engine(rate);
        let format = config.sample_format();
        let mut config: cpal::StreamConfig = config.clone().into();
        if let Some(frames) = size {
            config.buffer_size = cpal::BufferSize::Fixed(frames);
        }
        let stream = match format {
            cpal::SampleFormat::F32 => build::<f32>(device, config, core),
            cpal::SampleFormat::I16 => build::<i16>(device, config, core),
            cpal::SampleFormat::I32 => build::<i32>(device, config, core),
            cpal::SampleFormat::U16 => build::<u16>(device, config, core),
            cpal::SampleFormat::F64 => build::<f64>(device, config, core),
            f => return Err(trf!("unsupported audio output format {format}", format = f)),
        }?;
        stream.play().map_err(|e| trf!("audio output: {error}", error = e))?;
        Ok((control, stream))
    }
}

/// The audio callback's thread runs at the highest priority (Windows), so that a busy main thread does not keep
/// it waiting.
#[cfg(windows)]
fn raise_thread_priority() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut core::ffi::c_void;
        fn SetThreadPriority(thread: *mut core::ffi::c_void, priority: i32) -> i32;
    }
    const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
    // SAFETY: both are plain calls on the current thread's pseudo handle; a failure changes nothing.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
}

fn build<T>(device: &cpal::Device, config: cpal::StreamConfig, mut core: Core) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = config.channels as usize;
    let shared = core.shared.clone();
    let base = shared.base;
    #[cfg(debug_assertions)]
    let mut last_ns = 0u64;
    #[cfg(windows)]
    let mut raised = false;
    device
        .build_output_stream(
            config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                #[cfg(windows)]
                if !raised {
                    raised = true;
                    raise_thread_priority();
                }
                let called_ns = shared.base.elapsed().as_nanos() as u64;
                let ts = info.timestamp();
                let latency_ns = ts.playback.duration_since(ts.callback).as_nanos() as u64;
                let vol = f32::from_bits(shared.volume.load(Ordering::Relaxed));
                let ch = channels.max(1);
                #[cfg(debug_assertions)]
                {
                    let gap = called_ns.saturating_sub(last_ns);
                    if last_ns != 0 {
                        shared.max_gap_ns.fetch_max(gap, Ordering::Relaxed);
                    }
                    last_ns = called_ns;
                }
                core.process(data.len() / ch, called_ns, latency_ns, |i, [l, r]| {
                    for (c, s) in data[i * ch..(i + 1) * ch].iter_mut().enumerate() {
                        let v = match (channels, c) {
                            (1, _) => 0.5 * (l + r),
                            (_, 0) => l,
                            (_, 1) => r,
                            _ => 0.0,
                        };
                        *s = T::from_sample(v * vol);
                    }
                });
                #[cfg(debug_assertions)]
                shared.max_cb_ns.fetch_max((shared.base.elapsed().as_nanos() as u64).saturating_sub(called_ns), Ordering::Relaxed);
            },
            move |e| eprintln!("audio output: {e} (at {:.3} s)", base.elapsed().as_secs_f64()),
            None,
        )
        .map_err(|e| trf!("audio output: {error}", error = e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buffer_asked_for_is_80_ms_within_what_the_device_allows() {
        use cpal::SupportedBufferSize as B;
        assert_eq!(buffer_frames(48000, &B::Unknown), 3840);
        // Shared mode WASAPI reports its period as a range of one size: not a limit.
        assert_eq!(buffer_frames(48000, &B::Range { min: 480, max: 480 }), 3840);
        assert_eq!(buffer_frames(48000, &B::Range { min: 64, max: 2048 }), 2048);
        assert_eq!(buffer_frames(48000, &B::Range { min: 4096, max: 8192 }), 4096);
        assert_eq!(buffer_frames(44100, &B::Range { min: 64, max: 65536 }), 3528);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn dropouts_are_upward_steps_of_the_anchor_above_2_ms() {
        let mut a = Anchor::default();
        assert_eq!(a.note(1, 10.0), None);
        // Constant, a little jitter, a step down: nothing.
        assert_eq!(a.note(1, 10.0005), None);
        assert_eq!(a.note(1, 10.0), None);
        assert_eq!(a.note(1, 9.990), None);
        // Up by 1.5 ms: nothing; by 15.5 ms: a dropout.
        assert_eq!(a.note(1, 9.9915), None);
        let step = a.note(1, 10.007).unwrap();
        assert!((step - 0.0155).abs() < 1e-9);
        // A new stream or a callback without sound starts anew.
        assert_eq!(a.note(2, 20.0), None);
        a.reset();
        assert_eq!(a.note(2, 21.0), None);
    }
    use crate::cut::{GapFill, GapMode};

    struct Sine {
        rate: u32,
        freq: f64,
    }

    impl SampleSource for Sine {
        fn id(&self) -> u64 {
            1
        }
        fn rate(&self) -> u32 {
            self.rate
        }
        fn len(&self) -> Option<i64> {
            Some(self.rate as i64 * 60)
        }
        fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                let t = (start + i as i64) as f64 / self.rate as f64;
                *o = if t >= 0.0 { (t * self.freq * std::f64::consts::TAU).sin() as f32 * 0.5 } else { 0.0 };
            }
            true
        }
        fn version(&self) -> u64 {
            0
        }
    }

    /// Frequency from the zero crossings.
    fn freq(v: &[f32], rate: u32) -> f64 {
        let crossings = v.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        crossings as f64 * rate as f64 / v.len() as f64
    }

    fn request(mode: StretchMode, which: Which) -> Request {
        let src: Arc<dyn SampleSource> = Arc::new(Sine { rate: 16_000, freq: 440.0 });
        Request {
            tracks: [Some(src.clone()), Some(src)],
            start: 1.0,
            seconds: 2.0,
            out_rate: 48_000,
            which,
            edit: Edit::new(0.0),
            ratio: 0.96,
            mode,
            split: true,
        }
    }

    fn with_fx(which: Which, split: bool, fx: crate::drc::OriginalFx) -> Request {
        let mut req = request(StretchMode::Untouched, which);
        req.split = split;
        req.edit.original_fx = fx;
        req
    }

    fn middle(out: &[[f32; 2]]) -> std::ops::Range<usize> {
        // Without the 5 ms ramps at both ends.
        300..out.len() - 300
    }

    #[test]
    fn the_default_fx_leaves_the_original_exactly_as_it_is() {
        assert!(crate::drc::OriginalFx::default().is_neutral());
        let req = with_fx(Which::Original, false, Default::default());
        let out = render(&req);
        let n = out.len();
        let raw = read_resampled(req.tracks[0].as_ref().unwrap().as_ref(), req.start, 1.0, n, req.out_rate);
        for i in middle(&out) {
            assert_eq!(out[i], [raw[i], raw[i]], "at {i}");
        }
    }

    #[test]
    fn the_original_is_heard_with_the_static_gain_alone_mixed_and_split() {
        let fx = crate::drc::OriginalFx { gain_db: 3.0, ..Default::default() };
        let g = fx.static_gain();
        assert!(!fx.is_neutral());
        let neutral = |which, split| render(&with_fx(which, split, Default::default()));
        let gained = |which, split| render(&with_fx(which, split, fx));
        let (a, b) = (neutral(Which::Original, false), gained(Which::Original, false));
        for i in middle(&a) {
            assert!((b[i][0] - a[i][0] * g).abs() < 1e-6 && b[i][0] == b[i][1], "original alone at {i}");
        }
        // Both mixed: the original's half has the gain, the second track's not.
        let (second, mixed_n, mixed_g) = (neutral(Which::Second, false), neutral(Which::Both, false), gained(Which::Both, false));
        for i in middle(&a) {
            let want = 0.5 * (a[i][0] * g + second[i][0]);
            assert!((mixed_g[i][0] - want).abs() < 1e-6, "mixed at {i}: {} vs {want}", mixed_g[i][0]);
            assert!((mixed_n[i][0] - 0.5 * (a[i][0] + second[i][0])).abs() < 1e-6);
        }
        // Split: left is the original with the gain, right the second track unchanged.
        let (sn, sg) = (neutral(Which::Both, true), gained(Which::Both, true));
        for i in middle(&a) {
            assert!((sg[i][0] - sn[i][0] * g).abs() < 1e-6, "split left at {i}");
            assert_eq!(sg[i][1], sn[i][1], "split right at {i}");
        }
        // Only the second track: nothing of the original is heard.
        assert_eq!(gained(Which::Second, false), neutral(Which::Second, false));
    }

    #[test]
    fn the_original_is_heard_with_the_compressor_curve_whatever_the_start() {
        let fx = crate::drc::OriginalFx { drc: true, threshold_db: -20.0, ratio: 4.0, ..Default::default() };
        let render_at = |start: f64| {
            let mut req = with_fx(Which::Original, false, fx);
            req.start = start;
            req.seconds = 1.0;
            req
        };
        let req = render_at(4.0);
        let out = render(&req);
        // Raw times the curve's gain, the curve running from its pre-roll before the start.
        let src = req.tracks[0].clone().unwrap();
        let raw = read_resampled(src.as_ref(), req.start, 1.0, out.len(), req.out_rate);
        let mut curve = GainCurve::new(src.clone(), &fx, GainCurve::preroll_sample(src.rate(), req.start, &fx));
        for i in middle(&out) {
            let want = raw[i] * curve.gain_at(req.start + i as f64 / req.out_rate as f64);
            assert!((out[i][0] - want).abs() < 1e-6, "at {i}");
        }
        // The compressor really works: the level is lower than the raw one.
        assert!(out[24_000][0].abs() < raw[24_000].abs() || raw[24_000].abs() < 1e-3);
        // Another start, half a second later: the same sound at the same time.
        let later = render(&render_at(4.5));
        for j in 0..20_000usize {
            let i = 24_000 + j;
            if (500..out.len() - 300).contains(&i) && j < later.len() {
                let k = j; // later starts 0.5 s = 24000 samples after: sample j of it is sample 24000 + j of the first
                assert!((out[i][0] - later[k][0]).abs() < 2e-3 || k < 300, "start-independent at {i}");
            }
        }
    }

    #[test]
    fn a_fill_keeps_its_gain_and_the_direct_original_has_the_same() {
        // The second track is cut at 1.5 s and the right part starts 0.5 s later; the gap is filled from the original.
        let fill = GapFill { mode: GapMode::Original, crossfade: 0.01, ..GapFill::default() };
        let fx = crate::drc::OriginalFx { gain_db: 3.0, ..Default::default() };
        let g = fx.static_gain();
        let edit = |fx| Edit { cuts: vec![1.5], resume: vec![1.5], head: None, tail: None, offsets: vec![0.0, -0.5], gaps: vec![fill], original_fx: fx, pitch_cents: 0.0 };
        let make = |which, split, fx| {
            let mut req = request(StretchMode::Untouched, which);
            req.split = split;
            req.edit = edit(fx);
            req
        };
        let (n, g_split) = (render(&make(Which::Both, true, Default::default())), render(&make(Which::Both, true, fx)));
        let (s_n, s_g) = (render(&make(Which::Second, false, Default::default())), render(&make(Which::Second, false, fx)));
        // Second alone and the right side of the split are the same, and the fill (middle of the gap) has the gain.
        for i in 25_000..47_000 {
            assert_eq!(g_split[i][1], s_g[i][1], "right side at {i}");
            assert!((s_g[i][0] - s_n[i][0] * g).abs() < 1e-5, "fill at {i}");
        }
        // The direct original in the left side has the gain, everywhere.
        let o_g = render(&make(Which::Original, false, fx));
        for i in 0..g_split.len() {
            assert_eq!(g_split[i][0], o_g[i][0], "left side at {i}");
        }
        assert!(n.len() == g_split.len());
    }

    #[test]
    fn heard_position_is_behind_the_queued_one_by_the_latency() {
        // Callback at 1.000 s with 100 ms latency, buffer starts at sample 48000 (1 s of a 48 kHz stream).
        let (rate, len) = (48_000, 480_000);
        let at = |now_ms: u64| heard_seconds(48_000, 1_000_000_000, 100_000_000, now_ms * 1_000_000, rate, len);
        // At the callback itself the ears are 100 ms behind the start of the buffer.
        assert!((at(1000) - 0.9).abs() < 1e-9);
        // The first sample of the buffer is heard 100 ms later; then it advances with the clock.
        assert!((at(1100) - 1.0).abs() < 1e-9);
        assert!((at(1123) - 1.023).abs() < 1e-9);
        // Interpolated between callbacks, continuous with the next one (10 ms later: 480 samples more queued).
        let next = heard_seconds(48_000 + 480, 1_010_000_000, 100_000_000, 1_123_000_000, rate, len);
        assert!((next - at(1123)).abs() < 1e-9);
        // Never before the start or after the end.
        assert_eq!(heard_seconds(0, 1_000_000_000, 100_000_000, 1_000_000_000, rate, len), 0.0);
        assert_eq!(heard_seconds(len, 0, 0, 5_000_000_000, rate, len), 10.0);
        // No latency known: the queued position.
        assert!((heard_seconds(48_000, 1_000_000_000, 0, 1_000_000_000, rate, len) - 1.0).abs() < 1e-9);
    }

    fn ramp(from: u64, n: usize) -> Vec<[f32; 2]> {
        (0..n).map(|i| [(from + i as u64) as f32, -((from + i as u64) as f32)]).collect()
    }

    /// Runs the callback side for `n` frames and returns what it played (silence as `None`).
    fn pull(core: &mut Core, n: usize) -> Vec<Option<f32>> {
        let mut out = vec![None; n];
        let before = core.pos;
        let mut real = Vec::new();
        core.process(n, 0, 0, |i, f| real.push((i, f)));
        let played = if core.pos >= before { (core.pos - before) as usize } else { core.pos as usize };
        for (i, f) in real.into_iter().take(played) {
            out[i] = Some(f[0]);
        }
        out
    }

    #[test]
    fn a_played_vec_plays_to_its_end_and_then_nothing_plays() {
        let (ctl, mut core) = engine(1000);
        assert!(ctl.position().is_none());
        ctl.play(ramp(0, 100));
        assert!(ctl.position().is_some());
        let a = pull(&mut core, 60);
        assert_eq!(a[0], Some(0.0));
        assert_eq!(a[59], Some(59.0));
        assert!((ctl.position().unwrap() - 0.06).abs() < 1e-9);
        let b = pull(&mut core, 60);
        assert_eq!(b[39], Some(99.0));
        assert_eq!(b[40], None);
        assert!(ctl.position().is_none());
        assert!(ctl.heard_position().is_none());
    }

    #[test]
    fn chunks_play_gapless_and_a_dry_queue_stands_still() {
        let (ctl, mut core) = engine(1000);
        let feed = ctl.begin_stream();
        assert!(ctl.position().is_some(), "an open stream plays (waits for sound)");
        assert!(feed.push(Arc::new(Chunk { start: 0, frames: ramp(0, 40) })));
        assert!(feed.push(Arc::new(Chunk { start: 40, frames: ramp(40, 40) })));
        let a = pull(&mut core, 100);
        assert_eq!(a[39], Some(39.0));
        assert_eq!(a[40], Some(40.0));
        assert_eq!(a[79], Some(79.0));
        assert_eq!(a[80], None);
        // Dry: the position stands still, however long it takes, and the stream is still open.
        let p = ctl.position().unwrap();
        std::thread::sleep(Duration::from_millis(60));
        pull(&mut core, 50);
        assert_eq!(ctl.position().unwrap(), p);
        assert!((ctl.heard_position().unwrap() - 0.08).abs() < 1e-9, "{:?}", ctl.heard_position());
        // It goes on from the same frame when the next chunk comes.
        assert!(feed.push(Arc::new(Chunk { start: 80, frames: ramp(80, 20) })));
        let b = pull(&mut core, 30);
        assert_eq!(b[0], Some(80.0));
        assert_eq!(b[19], Some(99.0));
        assert_eq!(b[20], None);
        feed.finish();
        pull(&mut core, 10);
        assert!(ctl.position().is_none());
        #[cfg(debug_assertions)]
        assert!(ctl.underruns() >= 2);
    }

    #[test]
    fn a_cut_replaces_what_is_queued_after_it() {
        let (ctl, mut core) = engine(1000);
        let feed = ctl.begin_stream();
        for k in 0..4 {
            feed.push(Arc::new(Chunk { start: k * 50, frames: ramp(k * 50, 50) }));
        }
        let a = pull(&mut core, 30);
        assert_eq!(a[29], Some(29.0));
        // Replace from frame 80 (inside the second chunk): new frames count from 1000.
        assert!(feed.cut(80));
        assert_eq!(feed.total(), 80);
        feed.push(Arc::new(Chunk { start: 80, frames: ramp(1000, 40) }));
        let b = pull(&mut core, 80);
        assert_eq!(b[49], Some(79.0));
        assert_eq!(b[50], Some(1000.0));
        assert_eq!(b[79], Some(1029.0));
        // A cut that comes after the callback went past it: the new sound is played from where it is.
        // (It is at frame 110 now: the chunk from 100 is played from its eleventh frame.)
        feed.cut(100);
        feed.push(Arc::new(Chunk { start: 100, frames: ramp(2000, 30) }));
        let c = pull(&mut core, 10);
        assert_eq!(c[0], Some(2010.0));
        assert_eq!(c[9], Some(2019.0));
        let d = pull(&mut core, 20);
        assert_eq!(d[9], Some(2029.0));
        assert_eq!(d[10], None);
    }

    #[test]
    fn stopping_frees_everything_and_stale_chunks_are_ignored() {
        let (ctl, mut core) = engine(1000);
        let feed = ctl.begin_stream();
        let chunks: Vec<_> = (0..5).map(|k| Arc::new(Chunk { start: k * 50, frames: ramp(k * 50, 50) })).collect();
        for c in &chunks {
            feed.push(c.clone());
        }
        pull(&mut core, 70);
        ctl.stop();
        assert!(ctl.position().is_none());
        assert!(!feed.push(chunks[0].clone()), "a stopped stream takes nothing");
        let a = pull(&mut core, 20);
        assert!(a.iter().all(Option::is_none));
        ctl.reap();
        // Only the test's own references are left (the callback's queue is empty, its returns are reaped).
        for (k, c) in chunks.iter().enumerate() {
            assert_eq!(Arc::strong_count(c), 1, "chunk {k}");
        }
        // A new stream after the stop starts at 0 again.
        let feed2 = ctl.begin_stream();
        feed2.push(Arc::new(Chunk { start: 0, frames: ramp(7000, 10) }));
        assert_eq!(pull(&mut core, 5)[0], Some(7000.0));
    }

    #[test]
    fn a_stop_with_a_full_command_queue_silences_the_old_stream() {
        let (ctl, mut core) = engine(1000);
        let feed = ctl.begin_stream();
        feed.push(Arc::new(Chunk { start: 0, frames: ramp(0, 100) }));
        assert_eq!(pull(&mut core, 10)[9], Some(9.0));
        // The device stalls: the queue fills up, and the stop's command does not fit.
        while ctl.tx.try_send(Cmd::Finish { sid: 0 }).is_ok() {}
        let t = Instant::now();
        ctl.stop();
        assert!(t.elapsed() < Duration::from_millis(100), "the stop waited");
        assert!(ctl.position().is_none());
        assert!(pull(&mut core, 20).iter().all(Option::is_none), "the old stream still sounds");
        // The next play is heard.
        ctl.play(ramp(500, 10));
        assert_eq!(pull(&mut core, 5)[0], Some(500.0));
    }

    #[test]
    fn a_play_that_does_not_fit_in_the_queue_does_not_stay_playing() {
        let (ctl, mut core) = engine(1000);
        while ctl.tx.try_send(Cmd::Finish { sid: 0 }).is_ok() {}
        ctl.play(ramp(0, 100));
        pull(&mut core, 10);
        assert!(ctl.position().is_none());
    }

    /// Stands for the device's stream: says on which thread it was closed, slowly.
    struct FakeStream {
        closed: std::sync::mpsc::Sender<std::thread::ThreadId>,
        _core: Core,
    }

    impl Drop for FakeStream {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(300));
            let _ = self.closed.send(std::thread::current().id());
        }
    }

    /// A device that is there only when the returned sender is used; also where its closing is reported.
    fn slow_device() -> (impl FnOnce() -> Opening, std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<std::thread::ThreadId>) {
        let (closed_tx, closed) = std::sync::mpsc::channel();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let open = move || {
            Opening::start(
                move || {
                    let _ = gate.recv();
                    let (control, core) = engine(48_000);
                    Ok((control, FakeStream { closed: closed_tx, _core: core }))
                },
                || {},
            )
        };
        (open, go, closed)
    }

    fn arrival(wait: &mut SoundWait) -> Result<(Player, Option<Wanted>), String> {
        let started = Instant::now();
        loop {
            if let Some(r) = wait.poll() {
                return r;
            }
            assert!(started.elapsed() < Duration::from_secs(5), "never ready");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_slow_device_holds_nothing_up_and_the_latest_play_waits_for_it() {
        let (open, go, closed) = slow_device();
        let again = || -> Opening { panic!("opened twice") };
        let mut wait = SoundWait::default();
        let asked = Instant::now();
        wait.request(Wanted::Continuous, open);
        assert!(asked.elapsed() < Duration::from_millis(100), "the call waited");
        let second = Wanted::Stretch { which: Which::Second, start: 3.0 };
        wait.request(second, again);
        assert!(wait.waiting());
        assert!(wait.poll().is_none());
        // Said once, after half a second.
        let since = wait.opening.as_ref().unwrap().since();
        assert_eq!(wait.slow(since), Slow::Later(SLOW_OPEN));
        assert_eq!(wait.slow(since + SLOW_OPEN), Slow::Say);
        assert_eq!(wait.slow(since + SLOW_OPEN * 2), Slow::No);
        go.send(()).unwrap();
        let (player, wanted) = arrival(&mut wait).unwrap();
        assert_eq!(wanted, Some(second));
        assert!(!wait.waiting() && wait.poll().is_none());
        // Dropping the player is not waited for, and the device is closed on its own thread.
        let dropped = Instant::now();
        drop(player);
        assert!(dropped.elapsed() < Duration::from_millis(100), "the drop waited");
        let on = closed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(on, std::thread::current().id());
    }

    #[test]
    fn a_stop_while_the_device_opens_forgets_the_play() {
        let (open, go, _closed) = slow_device();
        let mut wait = SoundWait::default();
        wait.request(Wanted::Continuous, open);
        wait.forget();
        assert!(!wait.waiting());
        assert_eq!(wait.slow(Instant::now() + SLOW_OPEN * 2), Slow::No);
        assert!(wait.poll().is_none());
        go.send(()).unwrap();
        let (player, wanted) = arrival(&mut wait).unwrap();
        assert_eq!(wanted, None);
        assert!(player.position().is_none(), "sound started by itself");
    }

    #[test]
    fn an_opening_dropped_before_the_device_is_there_closes_it() {
        let (open, go, closed) = slow_device();
        let opening = open();
        let dropped = Instant::now();
        drop(opening);
        assert!(dropped.elapsed() < Duration::from_millis(100), "the drop waited");
        go.send(()).unwrap();
        closed.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn a_device_that_cannot_be_opened_is_reported_and_tried_again() {
        let fail = || Opening::start(|| Err::<(Control, ()), _>("no".to_owned()), || {});
        let mut wait = SoundWait::default();
        wait.request(Wanted::Continuous, fail);
        assert_eq!(arrival(&mut wait).err().as_deref(), Some("no"));
        assert!(!wait.waiting() && wait.opening.is_none());
        // The next play opens anew.
        wait.request(Wanted::Continuous, fail);
        assert!(wait.opening.is_some());
    }

    #[test]
    fn position_stays_exact_over_hours() {
        // 48 kHz: 3 h is 518 million frames, more than i32; 30 h is more than u32.
        let rate = 48_000u64;
        let (ctl, mut core) = engine(rate as u32);
        let feed = ctl.begin_stream();
        pull(&mut core, 1);
        for hours in [3u64, 30] {
            let start = hours * 3600 * rate;
            // (As if it had played that long: nothing is queued for so many frames.)
            core.pos = start;
            assert!(feed.push(Arc::new(Chunk { start, frames: ramp(0, 4800) })));
            pull(&mut core, 2400);
            let want = hours as f64 * 3600.0 + 0.05;
            assert!((ctl.position().unwrap() - want).abs() < 1e-6, "{hours} h: {:?}", ctl.position());
            let heard = ctl.heard_position().unwrap();
            assert!(heard <= want + 1e-6 && heard > hours as f64 * 3600.0 - 1.0, "{heard}");
            assert_eq!(feed.played(), start + 2400);
            // Over the whole way the seconds keep their millisecond (an f32 would lose it past a few minutes).
            let ms = (ctl.position().unwrap() * 1000.0).round() as u64;
            assert_eq!(ms, hours * 3600 * 1000 + 50);
        }
    }

    #[test]
    fn resample_changes_pitch_and_time_stretch_keeps_it() {
        let left = |f: &[[f32; 2]]| f.iter().map(|x| x[0]).collect::<Vec<_>>();
        let right = |f: &[[f32; 2]]| f.iter().map(|x| x[1]).collect::<Vec<_>>();
        let out = render(&request(StretchMode::Resample, Which::Both));
        assert_eq!(out.len(), 96_000);
        assert!((freq(&left(&out), 48_000) - 440.0).abs() < 2.0);
        assert!((freq(&right(&out), 48_000) - 440.0 * 0.96).abs() < 2.0);
        let out = render(&request(StretchMode::TimeStretch, Which::Second));
        let r = right(&out);
        assert!((freq(&r, 48_000) - 440.0).abs() < 4.0, "{}", freq(&r, 48_000));
        let rms = (r.iter().map(|s| s * s).sum::<f32>() / r.len() as f32).sqrt();
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.05, "{rms}");
    }

    #[test]
    fn pitch_shift_moves_the_frequency_and_keeps_the_timing() {
        let right = |f: &[[f32; 2]]| f[middle(f)].iter().map(|x| x[1]).collect::<Vec<_>>();
        for mode in [StretchMode::Untouched, StretchMode::Resample] {
            let plain = render(&request(mode, Which::Second));
            let base = if mode == StretchMode::Resample { 440.0 * 0.96 } else { 440.0 };
            assert!((freq(&right(&plain), 48_000) - base).abs() < 2.0);
            for cents in [-300.0, 71.67, 700.0] {
                let mut req = request(mode, Which::Second);
                req.edit.pitch_cents = cents;
                let out = render(&req);
                assert_eq!(out.len(), plain.len(), "{mode:?} {cents}");
                let want = base * 2f64.powf(cents / 1200.0);
                let got = freq(&right(&out), 48_000);
                assert!((got - want).abs() < 0.01 * want, "{mode:?} {cents} cents: {got} Hz, wanted {want}");
                let rms = |v: &[f32]| (v.iter().map(|s| s * s).sum::<f32>() / v.len() as f32).sqrt();
                assert!((rms(&right(&out)) - rms(&right(&plain))).abs() < 0.05, "{mode:?} {cents}: level");
            }
        }
    }

    #[test]
    fn pitch_shift_keeps_a_delay_and_a_cut_where_they_are() {
        // The same cut and delay with and without a pitch shift: the second track's sound starts at the same frame.
        let mut req = request(StretchMode::Untouched, Which::Second);
        let fill = GapFill { mode: GapMode::Silence, fade: 0.02, ..GapFill::default() };
        req.edit = Edit { cuts: vec![1.5], resume: vec![1.5], head: None, tail: None, offsets: vec![0.0, -0.5], gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 };
        let plain = render(&req);
        req.edit.pitch_cents = 120.0;
        let shifted = render(&req);
        let rms = |v: &[[f32; 2]], a: usize, b: usize| (v[a..b].iter().map(|s| s[1] * s[1]).sum::<f32>() / (b - a) as f32).sqrt();
        for (a, b) in [(1_000, 18_000), (26_000, 46_000), (54_000, 90_000)] {
            let (p, s) = (rms(&plain, a, b), rms(&shifted, a, b));
            assert!((p - s).abs() < 0.05 || (p < 1e-6) == (s < 1e-6), "{a}..{b}: {p} vs {s}");
        }
        assert_eq!(plain.len(), shifted.len());
    }

    #[test]
    fn no_pitch_is_the_plain_read_and_time_stretch_ignores_it() {
        // Untouched and Resample without a pitch shift are the plain resampled read, as they always were.
        for mode in [StretchMode::Untouched, StretchMode::Resample] {
            let req = request(mode, Which::Second);
            assert!(req.plan().is_none());
            let n = 96_000;
            let speed = if mode == StretchMode::Resample { 0.96 } else { 1.0 };
            let raw = read_resampled(req.tracks[1].as_ref().unwrap().as_ref(), req.start * speed, speed, n, req.out_rate);
            let out = render(&req);
            for i in middle(&out) {
                assert_eq!(out[i][1], raw[i], "{mode:?} {i}");
            }
        }
        // Time-stretch keeps the setting but does not apply it.
        let plain = render(&request(StretchMode::TimeStretch, Which::Second));
        let mut req = request(StretchMode::TimeStretch, Which::Second);
        req.edit.pitch_cents = 300.0;
        assert_eq!(req.plan(), Some(Plan { speed: 0.96, pitch: 1.0 }));
        assert!(render(&req) == plain);
    }

    #[test]
    fn second_track_plays_the_original_in_a_gap_filled_from_it() {
        // Gap from 1.5 s to 2.0 s filled from the original (a 440 Hz sine), the second track is silent.
        struct Silent;
        impl SampleSource for Silent {
            fn id(&self) -> u64 {
                2
            }
            fn rate(&self) -> u32 {
                16_000
            }
            fn len(&self) -> Option<i64> {
                Some(16_000 * 60)
            }
            fn read(&self, _start: i64, out: &mut [f32], _wait: bool) -> bool {
                out.fill(0.0);
                true
            }
            fn version(&self) -> u64 {
                0
            }
        }
        let mut req = request(StretchMode::Untouched, Which::Second);
        req.tracks[1] = Some(Arc::new(Silent));
        let fill = GapFill { mode: GapMode::Original, crossfade: 0.1, ..GapFill::default() };
        req.edit = Edit { cuts: vec![1.5], resume: vec![1.5], head: None, tail: None, offsets: vec![0.0, -0.5], gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 };
        let out = render(&req);
        let rms = |a: usize, b: usize| (out[a..b].iter().map(|s| s[1] * s[1]).sum::<f32>() / (b - a) as f32).sqrt();
        assert!(rms(0, 18_000) < 1e-6, "before the fill");
        assert!(rms(26_000, 46_000) > 0.3, "in the fill");
        assert!(rms(54_000, 90_000) < 1e-6, "after the fill");
    }

    fn wave(i: i64) -> f32 {
        if i >= 0 { 0.5 * (i as f64 * 0.37).sin() as f32 } else { 0.0 }
    }

    struct Wave;
    impl SampleSource for Wave {
        fn id(&self) -> u64 {
            3
        }
        fn rate(&self) -> u32 {
            1000
        }
        fn len(&self) -> Option<i64> {
            Some(60_000)
        }
        fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                *o = wave(start + i as i64);
            }
            true
        }
        fn version(&self) -> u64 {
            0
        }
    }

    /// Plays `edit` untouched at 1000 Hz and exports it; both must be the same (except the player's 5 ms fades at the
    /// ends). Returns the exported frames.
    fn played_equals_exported(edit: &Edit) -> Vec<f32> {
        let src: Arc<dyn SampleSource> = Arc::new(Wave);
        let req = Request {
            tracks: [None, Some(src)],
            start: 0.0,
            seconds: 0.4,
            out_rate: 1000,
            which: Which::Second,
            edit: edit.clone(),
            ratio: 1.0,
            mode: StretchMode::Untouched,
            split: true,
        };
        let played = render(&req);
        let bytes: Vec<u8> = (0..1000).flat_map(|i| wave(i).to_le_bytes()).collect();
        let mut out = Vec::new();
        crate::cut::render(edit, 1000, 1, &bytes[..], None, None, &mut out, &crate::cut::Progress::default()).unwrap();
        let exported: Vec<f32> = out.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        assert_eq!(played.len(), 400);
        // The first and last 5 ms are faded by the player.
        for i in 10..390 {
            // Past the end of the export (a tail) the player is silent.
            let want = exported.get(i).copied().unwrap_or(0.0);
            assert!((played[i][1] - want).abs() < 1e-4, "frame {i}: {} vs {}", played[i][1], want);
        }
        exported
    }

    #[test]
    fn repeat_gap_plays_the_same_samples_as_the_export() {
        let fill = GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.02, ..GapFill::default() };
        let edit = Edit { cuts: vec![0.100], resume: vec![0.100], head: None, tail: None, offsets: vec![0.0, -0.060], gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 };
        let exported = played_equals_exported(&edit);
        assert!((110..150).any(|i| exported[i].abs() > 0.1));
    }

    #[test]
    fn deleted_segments_play_the_same_samples_as_the_export() {
        let base = || Edit::new(0.0);
        let three = || {
            let mut e = base();
            for t in [0.1, 0.2] {
                let fill = GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.01, ..GapFill::default() };
                e.split(t, 0.01, fill).unwrap();
            }
            e
        };
        for (what, k, ripple) in [("middle", 1, false), ("middle, closed", 1, true), ("first", 0, false), ("first, closed", 0, true), ("last", 2, false)] {
            let mut edit = three();
            edit.delete_segment(k, ripple, 1.0).unwrap();
            let exported = played_equals_exported(&edit);
            assert!(exported.iter().any(|s| s.abs() > 0.1), "{what}");
            if k == 2 {
                assert_eq!(exported.len(), 200, "{what}: the output ends at the tail");
            }
        }
        // A deletion between two other cuts, with a gap before it.
        let mut edit = three();
        edit.offsets[1] = -0.03;
        edit.delete_segment(1, true, 1.0).unwrap();
        played_equals_exported(&edit);
    }

    #[test]
    fn three_repeats_play_the_same_samples_as_the_export() {
        // Gap 100 .. 170 ms, 20 ms crossfades: L = (110 + 2 * 20) / 3 = 50 ms, three copies (whole frames, so the
        // player, which interpolates, and the export read the same samples).
        let fill = GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.02, repeats: 3, ..GapFill::default() };
        let edit = Edit { cuts: vec![0.100], resume: vec![0.100], head: None, tail: None, offsets: vec![0.0, -0.070], gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 };
        assert_eq!(edit.joins()[0].repeat.unwrap().count, 3);
        let exported = played_equals_exported(&edit);
        assert!((110..160).any(|i| exported[i].abs() > 0.1));
    }

    #[test]
    fn partial_reads_give_the_same_samples_as_the_whole() {
        let src = Wave;
        for (t0, speed) in [(0.0, 1.0), (0.1234, 1.0), (-0.05, 0.96), (3.3333, 1.04)] {
            let whole = read_resampled(&src, t0, speed, 700, 1000);
            for part in [0..700, 0..1, 10..11, 123..456, 699..700, 300..700] {
                let got = read_resampled_part(&src, t0, speed, part.clone(), 1000);
                assert_eq!(got, whole[part.clone()], "t0 {t0} speed {speed} part {part:?}");
            }
        }
        // At another rate than the source's.
        let whole = read_resampled(&src, 0.77, 0.96, 900, 48_000);
        assert_eq!(read_resampled_part(&src, 0.77, 0.96, 400..800, 48_000), whole[400..800]);
    }

    #[test]
    fn time_stretched_copies_sound_like_the_audio_they_copy() {
        // A 440 Hz sine, gap 1.5 .. 2.0 s, 4 repeats with 20 ms crossfades.
        let fill = GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.02, repeats: 4, ..GapFill::default() };
        let mut req = request(StretchMode::TimeStretch, Which::Second);
        req.edit = Edit { cuts: vec![1.5], resume: vec![1.5], head: None, tail: None, offsets: vec![0.0, -0.5], gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 };
        assert_eq!(req.edit.joins()[0].repeat.unwrap().count, 4);
        let out = render(&req);
        let right: Vec<f32> = out.iter().map(|x| x[1]).collect();
        // Output rate 48 kHz, start 1 s: the gap is at samples 24000 .. 48000.
        let gap = &right[24_000..48_000];
        let rms = (gap.iter().map(|s| s * s).sum::<f32>() / gap.len() as f32).sqrt();
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.06, "{rms}");
        assert!((freq(gap, 48_000) - 440.0).abs() < 8.0, "{}", freq(gap, 48_000));
        // No hole at the joins of the copies (copy length (540 + 3 * 20) / 4 = 150 ms).
        let step = (0.130 * 48_000.0) as usize;
        let from = 24_000 - (0.02 * 48_000.0) as usize;
        for k in 1..4 {
            let at = from + k * step;
            let around = &right[at - 200..at + 1400];
            let peak = around.iter().fold(0f32, |m, s| m.max(s.abs()));
            assert!(peak > 0.3, "copy {k}: {peak}");
        }
    }

    #[test]
    fn second_track_is_silent_in_a_gap() {
        // The second track is cut at 1.5 s and the right part starts 0.5 s later: a gap from 1.5 s to 2.0 s.
        let mut req = request(StretchMode::Untouched, Which::Second);
        req.edit = Edit { cuts: vec![1.5], resume: vec![1.5], head: None, tail: None, offsets: vec![0.0, -0.5], gaps: vec![GapFill::default()], original_fx: Default::default(), pitch_cents: 0.0 };
        let out = render(&req);
        let rms = |a: usize, b: usize| (out[a..b].iter().map(|s| s[1] * s[1]).sum::<f32>() / (b - a) as f32).sqrt();
        assert!(rms(0, 20_000) > 0.3, "before the gap");
        assert!(rms(26_000, 46_000) < 1e-6, "in the gap");
        assert!(rms(52_000, 90_000) > 0.3, "after the gap");
    }
}
