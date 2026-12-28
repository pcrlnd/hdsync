//! The video preview through mpv: the app's side of `crate::mpv`. hdsync's sound is the master while playing: mpv
//! is paused and sought to the first picture, both start together, and mpv's speed is nudged to keep its pictures
//! on the sound. While nothing plays, mpv shows the picture at hdsync's position line, and what the user does in
//! mpv (seeks, steps, pause, play) moves hdsync.

use super::video_window::VideoSource;
use super::PitchApp;
use crate::config::VideoPlayer;
use crate::ffmpeg::VideoInfo;
use crate::i18n::tr;
use crate::mpv::{self, Action, Clock, Client, Ctl, Incoming, Kind, SyncControl, Tracker};
use crossbeam_channel::Receiver;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The sound waits at most this long for mpv's first picture.
pub(super) const READY_WAIT: Duration = Duration::from_secs(3);
/// Time between two comparisons of the sound and mpv's clock.
const CHECK_EVERY: Duration = Duration::from_millis(200);
/// mpv's reaction time to `pause=no` (measured: movement 15 ms after the command). After unpausing the first new
/// picture is queued at once and visible about one frame later, so this start already puts the visible picture
/// with the sound (no `display_lead` here).
const MPV_REACTION: Duration = Duration::from_millis(15);

/// How long the position line waits for mpv's paused picture after a continuous play.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(2);
/// The position line takes mpv's picture when it is this close (seconds).
const SETTLE_MAX: f64 = 0.3;

/// The position line after a continuous play stopped: `line` is it now, `from` what it was at the stop and `mpv`
/// the paused picture (source time). Its place is the picture's when the user has not moved it meanwhile and the
/// two are less than 0.3 s apart; else None (unchanged).
fn settle_position(line: f64, from: f64, mpv: f64) -> Option<f64> {
    (line == from && (mpv - line).abs() < SETTLE_MAX).then_some(mpv)
}

/// Which player the preview uses now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Active {
    None,
    Builtin,
    Mpv,
}

enum Phase {
    Idle,
    /// Paused and being sought to the first picture of the play.
    Preparing { target: f64, ready: bool, seek_sent: bool },
    /// The sound plays; mpv follows.
    Playing,
}

struct Bridge {
    client: Client,
    tracker: Tracker,
    path: PathBuf,
    info: Arc<VideoInfo>,
    phase: Phase,
    /// The position line the last time it was looked at while nothing played.
    pos_seen: Option<f64>,
    /// The source time mpv has to show (the newest wish; one seek is outstanding at a time).
    want: Option<f64>,
    /// Where mpv last said it was (source time): not to be sought back to.
    from_mpv: Option<f64>,
    /// A jump of the position line during playing that waits for the outstanding seek.
    pending_jump: Option<f64>,
    clock: Clock,
    ctl: SyncControl,
    /// The speed mpv has been told to run at.
    mpv_speed: f64,
    last_check: Instant,
    /// How long a seek takes until its first picture is queued (measured, `seek` to `playback-restart`); the place a
    /// seek aims at is that plus `display_lead` (the picture is visible that much later).
    seek_lead: f64,
    /// mpv's `options/video-sync` and `display-fps` (for `mpv::display_lead`).
    video_sync: String,
    display_fps: Option<f64>,
    seek_sent_at: Option<Instant>,
    /// The play that runs is a continuous one (not a fixed length one).
    cont_play: bool,
    /// After a continuous play stopped: the position line then, and when; it takes mpv's paused picture time.
    settle: Option<(f64, Instant)>,
    #[cfg(debug_assertions)]
    started: Instant,
    #[cfg(debug_assertions)]
    debug: debug::Stats,
}

impl Bridge {
    fn now(&self) -> f64 {
        self.client.secs(Instant::now())
    }

    /// How long after `time-pos` reported a picture it is visible (seconds).
    fn display_lead(&self) -> f64 {
        mpv::display_lead(&self.video_sync, self.display_fps)
    }

    fn frame(info: &VideoInfo) -> f64 {
        1.0 / crate::video::fps_f64(info)
    }

    fn send_pause(&mut self, paused: bool) {
        let now = self.now();
        self.tracker.own_pause(paused, now);
        self.client.send(vec![json!("set_property"), json!("pause"), json!(paused)]);
    }

    /// mpv runs at normal speed again (whatever the control had set).
    fn speed_to_one(&mut self) {
        if (self.mpv_speed - 1.0).abs() > 1e-9 {
            self.send_speed(1.0);
        }
    }

    fn send_speed(&mut self, speed: f64) {
        self.mpv_speed = speed;
        let now = self.now();
        self.tracker.own_speed(speed, now);
        self.clock.set_speed(now, speed);
        self.client.send(vec![json!("set_property"), json!("speed"), json!(speed)]);
    }

    /// Seeks to the picture at mpv time `t` (an exact picture time).
    fn send_seek(&mut self, t: f64) {
        let now = self.now();
        let id = self.client.send(vec![json!("seek"), json!(t), json!("absolute+exact")]);
        self.tracker.own_seek(t, id, now);
        self.seek_sent_at = Some(Instant::now());
        self.clock.reset();
        #[cfg(debug_assertions)]
        self.debug.log(format!("own seek to {t:.3}"));
    }
}

/// The state of the search for mpv (see [`MpvUi::search_state`]).
#[derive(Debug, Clone, PartialEq)]
pub(super) enum MpvSearch {
    Searching,
    Missing,
    /// The mpv, and whether it is the one the setting names.
    Found(PathBuf, bool),
}

#[derive(Default)]
pub(super) struct MpvUi {
    /// The running search (for this `mpv_path`) and its answer.
    search: Option<(String, Receiver<Option<(PathBuf, bool)>>)>,
    /// The answer: the mpv and whether it is the configured one.
    found: Option<(String, Option<(PathBuf, bool)>)>,
    bridge: Option<Bridge>,
    /// The "not found" message was shown for this search result.
    missing_told: bool,
}

impl MpvUi {
    /// The mpv that was found for the current setting, if the search is done and found one.
    pub fn found_path(&self, key: &str) -> Option<&PathBuf> {
        self.found.as_ref().filter(|f| f.0 == key).and_then(|f| f.1.as_ref()).map(|f| &f.0)
    }

    /// How the search for the current setting stands.
    pub fn search_state(&self, key: &str) -> MpvSearch {
        match self.found.as_ref().filter(|f| f.0 == key) {
            None => MpvSearch::Searching,
            Some((_, None)) => MpvSearch::Missing,
            Some((_, Some((p, configured)))) => MpvSearch::Found(p.clone(), *configured),
        }
    }
}

impl PitchApp {
    // ------------------------------------------------------------------------------------------ which player

    /// Looks for mpv in the background when the setting changed; takes in the answer.
    pub(super) fn mpv_search_poll(&mut self) {
        let key = self.cfg.mpv_path.trim().to_owned();
        if let Some((k, rx)) = &self.mpv.search {
            match rx.try_recv() {
                Ok(found) => {
                    self.mpv.found = Some((k.clone(), found));
                    self.mpv.search = None;
                    self.mpv.missing_told = false;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {}
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.mpv.found = Some((k.clone(), None));
                    self.mpv.search = None;
                }
            }
        }
        let have = self.mpv.found.as_ref().is_some_and(|f| f.0 == key);
        let searching = self.mpv.search.as_ref().is_some_and(|s| s.0 == key);
        if !have && !searching {
            let (tx, rx) = crossbeam_channel::bounded(1);
            let ctx = self.ctx.clone();
            let k = key.clone();
            std::thread::spawn(move || {
                let _ = tx.send(mpv::find(&k));
                ctx.request_repaint();
            });
            self.mpv.search = Some((key, rx));
        }
    }

    /// The player to show the video with: the setting, the built-in one for a video that only the second track
    /// has and when mpv is not found. `None` while mpv is still being looked for.
    pub(super) fn video_pick_player(&mut self) -> Active {
        let slot = self.video_source().map(|s| s.slot);
        if !self.cfg.video_preview || slot.is_none() {
            self.mpv.missing_told = false;
            return Active::None;
        }
        if self.cfg.video_player == VideoPlayer::Builtin || slot == Some(1) {
            return Active::Builtin;
        }
        let key = self.cfg.mpv_path.trim();
        match self.mpv.found.as_ref().filter(|f| f.0 == key) {
            None => Active::None,
            Some((_, Some(_))) => Active::Mpv,
            Some((_, None)) => {
                if !self.mpv.missing_told {
                    self.mpv.missing_told = true;
                    self.info(tr("mpv was not found, using the built-in player"));
                }
                Active::Builtin
            }
        }
    }

    /// The preview is not shown with mpv (any more): mpv quits (in the background).
    pub(super) fn mpv_close(&mut self) {
        self.mpv.bridge = None;
    }

    /// hdsync quits: mpv is asked to quit and waited for (about a second at most).
    pub(super) fn mpv_shutdown(&mut self) {
        if let Some(b) = self.mpv.bridge.take() {
            b.client.close();
        }
    }

    // ------------------------------------------------------------------------------------------ the frame

    /// Every frame while mpv is the player: starts it, takes in what it says, follows the position line and
    /// keeps its picture on the sound.
    pub(super) fn mpv_frame(&mut self) {
        if !self.mpv_ensure() {
            return;
        }
        loop {
            let Some(msg) = self.mpv.bridge.as_ref().and_then(|b| b.client.try_recv()) else { break };
            if !self.mpv_take(msg) {
                return;
            }
        }
        let now = self.mpv.bridge.as_ref().map_or(0.0, |b| b.now());
        let acts = self.mpv.bridge.as_mut().map(|b| b.tracker.tick(now)).unwrap_or_default();
        for a in acts {
            self.mpv_apply(a);
        }
        self.mpv_prepare_step();
        self.mpv_follow();
        self.mpv_control();
        self.mpv_settle();
        if let Some(b) = self.mpv.bridge.as_ref() {
            match b.phase {
                Phase::Playing => self.ctx.request_repaint_after(Duration::from_millis(50)),
                Phase::Preparing { .. } => self.ctx.request_repaint_after(Duration::from_millis(20)),
                Phase::Idle if b.tracker.timers_pending() || !b.tracker.loaded() => self.ctx.request_repaint_after(Duration::from_millis(40)),
                Phase::Idle => {}
            }
        }
        #[cfg(debug_assertions)]
        self.debug_mpv_frame();
    }

    /// Starts mpv for the original's video (its file, or the external video), or loads another file into the running one. False: no mpv now.
    fn mpv_ensure(&mut self) -> bool {
        let Some(VideoSource { path, info, .. }) = self.video_source().filter(|s| s.slot == 0) else {
            if self.tracks[0].is_none() {
                self.mpv.bridge = None;
            }
            return false;
        };
        if let Some(b) = self.mpv.bridge.as_mut() {
            if b.path != path || *b.info != *info {
                // Another original or video: loaded into the running mpv, paused, at the position line.
                b.client.cancel_scheduled();
                b.phase = Phase::Idle;
                let now = b.now();
                b.tracker.begin_load(Bridge::frame(&info), now);
                b.client.send(vec![json!("loadfile"), json!(path.to_string_lossy()), json!("replace")]);
                b.path = path;
                b.info = info;
                b.pos_seen = None;
                b.want = None;
                b.from_mpv = None;
                b.pending_jump = None;
                b.clock.reset();
                b.ctl.reset();
            }
            return true;
        }
        let key = self.cfg.mpv_path.trim().to_owned();
        let Some(program) = self.mpv.found_path(&key).cloned() else { return false };
        let ctx = self.ctx.clone();
        match Client::start(&program, &path, Arc::new(move || ctx.request_repaint())) {
            Ok(client) => {
                let frame = Bridge::frame(&info);
                self.mpv.bridge = Some(Bridge {
                    client,
                    tracker: Tracker::new(frame),
                    path,
                    info,
                    phase: Phase::Idle,
                    pos_seen: None,
                    want: None,
                    from_mpv: None,
                    pending_jump: None,
                    clock: Clock::new(),
                    ctl: SyncControl::new(),
                    mpv_speed: 1.0,
                    last_check: Instant::now(),
                    seek_lead: 0.25,
                    video_sync: String::new(),
                    display_fps: None,
                    seek_sent_at: None,
                    cont_play: false,
                    settle: None,
                    #[cfg(debug_assertions)]
                    started: Instant::now(),
                    #[cfg(debug_assertions)]
                    debug: debug::Stats::default(),
                });
                if let Some(b) = self.mpv.bridge.as_mut() {
                    let now = b.now();
                    b.tracker.begin_load(frame, now);
                }
                true
            }
            Err(e) => {
                crate::console::log(format!("mpv: {e}"));
                self.error(e);
                self.cfg.video_preview = false;
                false
            }
        }
    }

    /// One message from mpv. False: the frame is over (mpv closed).
    fn mpv_take(&mut self, msg: Incoming) -> bool {
        let Some(b) = self.mpv.bridge.as_mut() else { return false };
        match msg.kind {
            Kind::Connected => {
                #[cfg(debug_assertions)]
                b.debug.log("connected".into());
                true
            }
            Kind::Closed(reason) => {
                // mpv was closed (by the user): the preview is off, as when the built-in window is closed.
                crate::console::log(format!("mpv closed: {reason}"));
                self.mpv.bridge = None;
                self.cfg.video_preview = false;
                self.stop_play();
                false
            }
            Kind::Msg(m) => {
                let at = b.client.secs(msg.at);
                match &m {
                    mpv::Msg::Event(mpv::Event::VideoSync(v)) => b.video_sync = v.clone(),
                    mpv::Msg::Event(mpv::Event::DisplayFps(f)) => b.display_fps = *f,
                    _ => {}
                }
                if let (mpv::Msg::Event(mpv::Event::TimePos(Some(p))), Phase::Playing) = (&m, &b.phase) {
                    if !b.tracker.busy() {
                        b.clock.note(at, *p);
                    }
                }
                #[cfg(debug_assertions)]
                b.debug.event(at, &m);
                let acts = b.tracker.on_msg(at, &m);
                for a in acts {
                    self.mpv_apply(a);
                }
                true
            }
        }
    }

    /// What the tracker found out becomes a change in mpv or in hdsync.
    fn mpv_apply(&mut self, a: Action) {
        let busy = self.preparing_or_playing();
        let continuous = self.cont.is_some();
        let settling = self.cont_settling();
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        let info = b.info.clone();
        let user_pos = |t: f64| mpv::source_of_mpv(&info, t).max(0.0);
        #[cfg(debug_assertions)]
        b.debug.action(&a);
        match a {
            Action::QueryPos => {
                let id = b.client.send(vec![json!("get_property"), json!("time-pos")]);
                b.tracker.note_query(id);
            }
            Action::Loaded => {}
            Action::OwnSeekDone(_) => {
                b.clock.reset();
                if let Some(t) = b.seek_sent_at.take() {
                    b.seek_lead = (0.5 * b.seek_lead + 0.5 * t.elapsed().as_secs_f64()).clamp(0.1, 0.6);
                }
                if let Phase::Preparing { target, ready, seek_sent } = &mut b.phase {
                    if *seek_sent && b.tracker.last_pos().is_some_and(|p| (p - *target).abs() < 0.5 * Bridge::frame(&info)) {
                        *ready = true;
                    }
                }
                let _ = settling;
            }
            Action::OwnSeekLost => {
                b.seek_sent_at = None;
                if let Phase::Preparing { seek_sent, .. } = &mut b.phase {
                    // Tried again by the next step.
                    *seek_sent = false;
                }
            }
            Action::ResetSpeed => {
                let s = b.mpv_speed;
                b.send_speed(s);
            }
            Action::UserSeek(p) => {
                let src = user_pos(p);
                b.from_mpv = Some(src);
                b.pos_seen = Some(src);
                b.want = None;
                b.clock.reset();
                if matches!(b.phase, Phase::Playing) {
                    b.ctl.after_jump();
                    b.speed_to_one();
                }
                #[cfg(debug_assertions)]
                b.debug.user(format!("seek to {src:.3} (mpv {p:.3})"));
                if busy && !continuous {
                    // A fixed length playback (or one waiting to start): ends, the position line goes there.
                    self.stop_play();
                }
                self.pos = src;
                if let Some(b) = self.mpv.bridge.as_mut() {
                    b.pos_seen = Some(src);
                }
                self.clamp_pos();
            }
            Action::UserPause => {
                #[cfg(debug_assertions)]
                b.debug.user("pause".into());
                if busy {
                    self.stop_play();
                }
                if let Some(b) = self.mpv.bridge.as_mut() {
                    b.pos_seen = Some(self.pos);
                }
            }
            Action::UserPlay(p) => {
                let src = user_pos(p);
                #[cfg(debug_assertions)]
                b.debug.user(format!("play from {src:.3} (mpv {p:.3})"));
                b.from_mpv = Some(src);
                // mpv runs until the synchronized start pauses it: its pictures are not the user's steps.
                b.tracker.forget_pos();
                b.tracker.set_playing(true);
                if !busy {
                    self.pos = src;
                    self.clamp_pos();
                    self.play_continuous();
                    if self.cont.is_none() {
                        // Playing cannot start: mpv does not run on alone.
                        self.mpv_abort_play();
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------------------------------ playing

    /// A play key was pressed for a start at timeline time `start`: mpv is paused and sought to the first picture.
    pub(super) fn mpv_prepare(&mut self, start: f64) {
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        b.client.cancel_scheduled();
        let target = mpv::picture_time(&b.info, start);
        b.phase = Phase::Preparing { target, ready: false, seek_sent: false };
        b.cont_play = false;
        b.settle = None;
        b.tracker.set_playing(true);
        b.want = None;
        b.pending_jump = None;
        b.clock.reset();
        b.ctl.reset();
        b.client.set_fast(false);
        if b.tracker.paused() != Some(true) {
            b.send_pause(true);
        }
        b.speed_to_one();
        #[cfg(debug_assertions)]
        b.debug.prepared();
    }

    /// Sends the seek of a play start when mpv is free for it; ready when it has arrived (or was not needed).
    fn mpv_prepare_step(&mut self) {
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        let Phase::Preparing { target, ready, seek_sent } = &b.phase else { return };
        let (target, ready, seek_sent) = (*target, *ready, *seek_sent);
        if ready || seek_sent || !b.tracker.loaded() || b.tracker.own_pending() {
            return;
        }
        let there = b.tracker.last_pos().is_some_and(|p| (p - target).abs() < 0.5 * Bridge::frame(&b.info));
        if there {
            b.phase = Phase::Preparing { target, ready: true, seek_sent: true };
        } else {
            b.send_seek(target);
            b.phase = Phase::Preparing { target, ready: false, seek_sent: true };
        }
    }

    /// The sound is rendered and waits for mpv's first picture of the play.
    pub(super) fn mpv_waiting(&self) -> bool {
        self.mpv.bridge.as_ref().is_some_and(|b| matches!(b.phase, Phase::Preparing { ready: false, .. }))
    }

    /// Both start: the sound is starting now, and mpv is told to run so that its first picture changes when the
    /// first sound is heard (the output latency later, less mpv's own reaction time).
    pub(super) fn mpv_sound_started(&mut self, _start: f64) {
        let continuous = self.cont.is_some();
        let latency = self.player.as_ref().map_or(Duration::ZERO, |p| p.latency());
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        self.vid.prepared_at = None;
        match b.phase {
            Phase::Preparing { ready: true, .. } => {
                let due = Instant::now() + latency.saturating_sub(MPV_REACTION);
                b.phase = Phase::Playing;
                b.cont_play = continuous;
                b.tracker.set_playing(true);
                b.clock.reset();
                b.ctl.reset();
                b.last_check = Instant::now();
                b.client.set_fast(true);
                let now = b.now();
                b.tracker.own_pause(false, now);
                b.client.send_at(vec![json!("set_property"), json!("pause"), json!(false)], Some(due));
                #[cfg(debug_assertions)]
                b.debug.sound_started(latency);
            }
            Phase::Preparing { .. } => {
                // mpv has no picture yet: this play goes without it.
                b.phase = Phase::Idle;
                b.tracker.set_playing(false);
                b.client.cancel_scheduled();
                #[cfg(debug_assertions)]
                b.debug.log("sound started before mpv was ready".into());
            }
            _ => {}
        }
    }

    /// Playing stops (or the picture preview is stopped for another reason): mpv pauses and stays on its last
    /// frame. The position line stays where it is.
    pub(super) fn mpv_stop(&mut self) {
        let pos = self.pos;
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        if matches!(b.phase, Phase::Idle) {
            return;
        }
        b.client.cancel_scheduled();
        // A continuous play that stops: the position line takes mpv's paused picture (see `settle_position`).
        b.settle = (matches!(b.phase, Phase::Playing) && b.cont_play).then(|| (pos, Instant::now()));
        b.phase = Phase::Idle;
        b.tracker.set_playing(false);
        b.client.set_fast(false);
        b.send_pause(true);
        b.speed_to_one();
        b.ctl.reset();
        b.clock.reset();
        b.pos_seen = Some(pos);
        b.want = None;
        b.pending_jump = None;
        #[cfg(debug_assertions)]
        b.debug.stopped();
    }

    /// Playing from mpv could not start: mpv is paused again, idle, and the position line follows its picture.
    fn mpv_abort_play(&mut self) {
        let pos = self.pos;
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        b.client.cancel_scheduled();
        b.phase = Phase::Idle;
        b.cont_play = false;
        b.tracker.set_playing(false);
        b.client.set_fast(false);
        b.send_pause(true);
        b.speed_to_one();
        b.ctl.reset();
        b.clock.reset();
        b.pos_seen = Some(pos);
        b.want = None;
        b.pending_jump = None;
        b.settle = Some((pos, Instant::now()));
    }

    /// After a continuous play stopped, once mpv's pause is confirmed: the position line takes its picture time
    /// (no seek: `pos_seen` follows).
    fn mpv_settle(&mut self) {
        let pos = self.pos;
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        let Some((from, at)) = b.settle else { return };
        if !matches!(b.phase, Phase::Idle) || at.elapsed() > SETTLE_TIMEOUT {
            b.settle = None;
            return;
        }
        if b.tracker.paused() != Some(true) || b.tracker.pause_pending() || b.tracker.busy() {
            // The pause (or a seek) is not settled yet.
            if pos != from {
                b.settle = None;
            }
            return;
        }
        let Some(p) = b.tracker.last_pos() else { return };
        b.settle = None;
        if let Some(src) = settle_position(pos, from, mpv::source_of_mpv(&b.info, p)) {
            b.pos_seen = Some(src);
            b.from_mpv = Some(src);
            self.pos = src;
            self.clamp_pos();
        }
    }

    /// The position line was moved by the user during continuous playing: mpv goes there too (it plays on).
    pub(super) fn mpv_jump(&mut self, pos: f64) {
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        if !matches!(b.phase, Phase::Playing) {
            return;
        }
        if b.from_mpv.is_some_and(|f| (f - pos).abs() < Bridge::frame(&b.info)) {
            return;
        }
        b.pending_jump = Some(pos);
        b.clock.reset();
        b.ctl.after_jump();
        b.speed_to_one();
    }

    /// The timeline time being heard now, while something plays.
    fn heard_timeline(&self) -> Option<f64> {
        if self.cont.is_some() {
            self.cont_heard()
        } else {
            self.player.as_ref()?.heard_position().map(|h| self.play_start + h)
        }
    }

    /// Playing: compares the sound with mpv's clock about five times a second and corrects.
    fn mpv_control(&mut self) {
        let playing_phase = self.mpv.bridge.as_ref().is_some_and(|b| matches!(b.phase, Phase::Playing));
        if !playing_phase {
            return;
        }
        // The play ended by itself (a fixed length one): mpv pauses and stays.
        if !self.preparing_or_playing() {
            self.mpv_stop();
            return;
        }
        let heard = self.heard_timeline();
        let settling = self.cont_settling();
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        // A jump of the position line waits for the seek that is under way.
        if let Some(p) = b.pending_jump {
            if b.tracker.loaded() && !b.tracker.own_pending() {
                b.pending_jump = None;
                let t = mpv::picture_time(&b.info, p + b.seek_lead + b.display_lead());
                b.send_seek(t);
                b.from_mpv = None;
            }
            return;
        }
        if b.tracker.busy() || settling {
            b.clock.reset();
            b.ctl.hold();
            return;
        }
        let Some(heard) = heard else { return };
        let h = mpv::mpv_of_source(&b.info, heard);
        let w = b.now();
        // mpv's clock minus the time the picture takes to get on the screen: what is visible.
        let Some(c) = b.clock.at(w).map(|c| c - b.display_lead()) else { return };
        #[cfg(debug_assertions)]
        b.debug.sample(c - h);
        if b.last_check.elapsed() < CHECK_EVERY {
            return;
        }
        b.last_check = Instant::now();
        match b.ctl.update(c - h) {
            Ctl::Keep => {}
            Ctl::Speed(s) => {
                b.send_speed(s);
                #[cfg(debug_assertions)]
                b.debug.log(format!("speed {s:.3} (error {:.1} ms)", (c - h) * 1000.0));
            }
            Ctl::Seek => {
                let t = mpv::picture_time(&b.info, heard + b.seek_lead + b.display_lead());
                #[cfg(debug_assertions)]
                b.debug.log(format!("resync seek (error {:.1} ms)", (c - h) * 1000.0));
                b.speed_to_one();
                b.send_seek(t);
            }
        }
    }

    // ------------------------------------------------------------------------------------------ stopped

    /// Not playing: when the position line moved, mpv shows that picture (one seek outstanding, the newest
    /// wins). The position alone changes nothing: only a move does, so a pause that stays on the last frame is
    /// not sought back.
    fn mpv_follow(&mut self) {
        let busy = self.preparing_or_playing();
        let pos = self.pos;
        let Some(b) = self.mpv.bridge.as_mut() else { return };
        if busy || !matches!(b.phase, Phase::Idle) {
            b.pos_seen = Some(pos);
            return;
        }
        if !b.tracker.loaded() {
            return;
        }
        if b.pos_seen != Some(pos) {
            b.pos_seen = Some(pos);
            b.want = Some(pos);
        }
        let Some(want) = b.want else { return };
        if b.tracker.own_pending() || b.tracker.busy() {
            return;
        }
        b.want = None;
        let t = mpv::picture_time(&b.info, want);
        let there = b.tracker.last_pos().is_some_and(|p| (p - t).abs() < 0.5 * Bridge::frame(&b.info));
        if !there {
            b.send_seek(t);
        }
    }
}

// ---------------------------------------------------------------------------------------------- debug hooks

#[cfg(debug_assertions)]
pub(super) mod debug {
    //! What the debug runs print about mpv: the time until it is ready, the sound's start delay, how far the sound
    //! is from mpv's clock, the seeks and speed changes, and every event taken as the user's.

    use crate::mpv::{Action, Client, Msg};
    use std::time::{Duration, Instant};

    /// The `bridge` mode: a second connection that acts as the user, and where the script is.
    #[derive(Default)]
    pub struct Script {
        pub step: usize,
        pub due: Option<Instant>,
        pub user: Option<Client>,
    }

    pub struct Stats {
        pub created: Instant,
        pub ready_after: Option<Duration>,
        prepared_at: Option<Instant>,
        pub sound_delay: Option<Duration>,
        started_at: Option<Instant>,
        /// (seconds since the sound started, heard minus mpv clock) in seconds.
        samples: Vec<(f64, f64)>,
        pub seeks: u32,
        pub speeds: u32,
        pub user: Vec<String>,
        pub log: Vec<String>,
    }

    impl Default for Stats {
        fn default() -> Self {
            Self { created: Instant::now(), ready_after: None, prepared_at: None, sound_delay: None, started_at: None, samples: Vec::new(), seeks: 0, speeds: 0, user: Vec::new(), log: Vec::new() }
        }
    }

    impl Stats {
        pub fn log(&mut self, text: String) {
            if std::env::var_os("HDSYNC_DEBUG_MPV_LOG").is_some() {
                println!("mpv debug {:7.3}: {text}", self.created.elapsed().as_secs_f64());
            }
            if text.starts_with("own seek") || text.starts_with("resync") {
                self.seeks += 1;
            }
            if text.starts_with("speed") {
                self.speeds += 1;
            }
            self.log.push(text);
        }

        pub fn event(&mut self, at: f64, m: &Msg) {
            if std::env::var_os("HDSYNC_DEBUG_MPV_LOG").is_some() && !matches!(m, Msg::Event(crate::mpv::Event::TimePos(_))) {
                println!("mpv debug {at:7.3}: {m:?}");
            }
        }

        pub fn action(&mut self, a: &Action) {
            if std::env::var_os("HDSYNC_DEBUG_MPV_LOG").is_some() && *a != Action::QueryPos {
                println!("mpv debug: action {a:?}");
            }
        }

        pub fn user(&mut self, text: String) {
            println!("mpv debug: taken as the user's: {text}");
            self.user.push(text);
        }

        pub fn prepared(&mut self) {
            self.prepared_at = Some(Instant::now());
            self.samples.clear();
        }

        pub fn sound_started(&mut self, latency: Duration) {
            self.sound_delay = self.prepared_at.map(|p| p.elapsed());
            self.started_at = Some(Instant::now());
            self.log(format!("sound started {:?} after the key, output latency {latency:?}", self.sound_delay));
        }

        pub fn stopped(&mut self) {
            self.log("stopped".into());
        }

        pub fn sample(&mut self, err: f64) {
            if let Some(s) = self.started_at {
                self.samples.push((s.elapsed().as_secs_f64(), err));
            }
        }

        /// The lines of the end report (and forgets the samples).
        pub fn report(&mut self) -> Vec<String> {
            let mut out = Vec::new();
            out.push(format!("mpv ready after {:?}", self.ready_after));
            out.push(format!("sound start delay {:?}", self.sound_delay));
            let late: Vec<f64> = self.samples.iter().filter(|(t, _)| *t > 1.0).map(|(_, e)| *e).collect();
            if late.is_empty() {
                out.push("heard minus mpv clock: no samples after the first second".into());
            } else {
                let mean = late.iter().sum::<f64>() / late.len() as f64;
                let min = late.iter().cloned().fold(f64::MAX, f64::min);
                let max = late.iter().cloned().fold(f64::MIN, f64::max);
                // The sign: mpv ahead of the sound is positive in the error; the report is heard minus mpv.
                out.push(format!("heard minus mpv clock after 1 s (ms): samples {} mean {:.1} min {:.1} max {:.1}", late.len(), -mean * 1000.0, -max * 1000.0, -min * 1000.0));
            }
            out.push(format!("seeks {} speed changes {}", self.seeks, self.speeds));
            out.push(format!("events taken as the user's: {:?}", self.user));
            self.samples.clear();
            out
        }
    }
}

#[cfg(debug_assertions)]
impl PitchApp {
    /// mpv is up with its first picture and nothing is going on.
    pub(super) fn debug_mpv_ready(&self) -> bool {
        self.mpv.bridge.as_ref().is_some_and(|b| b.tracker.loaded() && !b.tracker.busy() && b.tracker.last_pos().is_some() && matches!(b.phase, Phase::Idle) && b.pos_seen.is_some() && b.want.is_none())
    }

    fn debug_mpv_frame(&mut self) {
        let ready = self.debug_mpv_ready();
        if let Some(b) = self.mpv.bridge.as_mut() {
            if ready && b.debug.ready_after.is_none() {
                b.debug.ready_after = Some(b.started.elapsed());
            }
        }
    }

    pub(super) fn debug_mpv_report(&mut self) -> Vec<String> {
        self.mpv.bridge.as_mut().map(|b| b.debug.report()).unwrap_or_default()
    }

    /// mpv's position (mpv time) and the position line, for the scripted check.
    pub(super) fn debug_mpv_state(&self) -> Option<(Option<f64>, Option<bool>)> {
        self.mpv.bridge.as_ref().map(|b| (b.tracker.last_pos(), b.tracker.paused()))
    }

    /// The scripted peer of the `bridge` mode: a second IPC connection that acts as the user.
    pub(super) fn debug_mpv_ipc_name(&self) -> Option<String> {
        self.mpv.bridge.as_ref().map(|b| b.client.ipc_name().to_owned())
    }

    pub(super) fn debug_mpv_info(&self) -> Option<Arc<VideoInfo>> {
        self.mpv.bridge.as_ref().map(|b| b.info.clone())
    }
}

#[cfg(debug_assertions)]
impl PitchApp {
    /// What hdsync and mpv show now, for the scripted check.
    fn debug_snapshot(&self, label: &str) {
        let (mpv_src, paused) = match (self.debug_mpv_state(), self.debug_mpv_info()) {
            (Some((last, paused)), Some(info)) => (last.map(|p| (mpv::source_of_mpv(&info, p) * 1000.0).round() / 1000.0), paused),
            _ => (None, None),
        };
        println!(
            "bridge: after {label}: position line {:.3}, hdsync playing {} (continuous {}), mpv shows source time {mpv_src:?}, mpv paused {paused:?}",
            self.pos,
            self.preparing_or_playing(),
            self.cont.is_some()
        );
    }

    /// Runs the scripted check, one step at a time, through a second IPC connection that acts as the user.
    /// True when it is over.
    pub(super) fn debug_bridge(&mut self, ctx: &eframe::egui::Context) -> bool {
        let Some(info) = self.debug_mpv_info() else { return false };
        let mut sc = std::mem::take(&mut self.vid.debug.script);
        let done = self.debug_bridge_step(&mut sc, &info, ctx);
        self.vid.debug.script = sc;
        done
    }

    fn debug_bridge_step(&mut self, sc: &mut debug::Script, info: &Arc<VideoInfo>, ctx: &eframe::egui::Context) -> bool {
        if sc.user.is_none() {
            let Some(name) = self.debug_mpv_ipc_name() else { return false };
            let repaint = ctx.clone();
            sc.user = Some(Client::attach(&name, Arc::new(move || repaint.request_repaint())));
            sc.due = Some(Instant::now() + Duration::from_millis(500));
            println!("bridge: second connection to mpv opened; start: position line {:.3}", self.pos);
            return false;
        }
        if sc.due.is_some_and(|d| Instant::now() < d) {
            return false;
        }
        let at = |sc: &mut debug::Script, ms: u64| sc.due = Some(Instant::now() + Duration::from_millis(ms));
        let user = sc.user.as_mut().expect("connected");
        let seek = |user: &mut Client, source: f64| {
            user.send(vec![json!("seek"), json!(mpv::picture_time(info, source)), json!("absolute+exact")]);
        };
        let step = sc.step;
        sc.step += 1;
        match step {
            0 => {
                seek(user, 5.0);
                at(sc, 900);
            }
            1 => {
                self.debug_snapshot("the user seeks to 5.000 s in mpv (stopped)");
                user.send(vec![json!("frame-step")]);
                at(sc, 900);
            }
            2 => {
                self.debug_snapshot("the user steps one frame forward (stopped)");
                user.send(vec![json!("frame-back-step")]);
                at(sc, 900);
            }
            3 => {
                self.debug_snapshot("the user steps one frame back (stopped)");
                seek(user, 12.0);
                at(sc, 900);
            }
            4 => {
                self.debug_snapshot("the user seeks to 12.000 s (stopped)");
                self.pos = 3.0;
                at(sc, 900);
            }
            5 => {
                self.debug_snapshot("the position line moved to 3.000 s in hdsync (stopped)");
                self.pos = 12.0;
                at(sc, 900);
            }
            6 => {
                self.debug_snapshot("the position line moved to 12.000 s in hdsync (stopped)");
                user.send(vec![json!("set_property"), json!("pause"), json!(false)]);
                at(sc, 2500);
            }
            7 => {
                self.debug_snapshot("the user unpauses mpv (stopped): continuous playing is expected");
                if !self.preparing_or_playing() {
                    println!("bridge: nothing plays (no audio output?): the playing steps are skipped");
                    user.send(vec![json!("set_property"), json!("pause"), json!(true)]);
                    sc.step = 12;
                    at(sc, 800);
                    return false;
                }
                seek(user, 30.0);
                at(sc, 2000);
            }
            8 => {
                self.debug_snapshot("the user seeks to 30.000 s while playing (continuous): the sound goes on from there");
                user.send(vec![json!("set_property"), json!("pause"), json!(true)]);
                at(sc, 900);
            }
            9 => {
                self.debug_snapshot("the user pauses mpv while playing: hdsync stops");
                self.cfg.play_seconds = 6.0;
                self.play(crate::playback::Which::Original);
                at(sc, 2500);
            }
            10 => {
                self.debug_snapshot("a fixed length play from hdsync (6 s) after 2.5 s");
                seek(user, 8.0);
                at(sc, 1200);
            }
            11 => {
                self.debug_snapshot("the user seeks to 8.000 s during the fixed length play: it stops, the position line goes there");
                at(sc, 300);
            }
            12 => {
                // Playing started by hdsync and ended by itself: mpv stays on its last frame.
                self.cfg.play_seconds = 1.5;
                self.pos = 20.0;
                at(sc, 600);
            }
            13 => {
                self.play(crate::playback::Which::Original);
                at(sc, 4000);
            }
            14 => {
                self.debug_snapshot("a fixed length play of 1.5 s from 20.000 s, 4 s after its start: it ended, mpv stays on its last frame");
                return true;
            }
            _ => return true,
        }
        false
    }
}

#[cfg(test)]
mod settle_tests {
    use super::settle_position;

    #[test]
    fn the_position_line_takes_mpvs_picture_when_close_and_unmoved() {
        assert_eq!(settle_position(31.668, 31.668, 31.782), Some(31.782));
        assert_eq!(settle_position(41.884, 41.884, 41.917), Some(41.917));
        // Moved by the user meanwhile.
        assert_eq!(settle_position(10.0, 31.668, 31.782), None);
        // Too far.
        assert_eq!(settle_position(31.0, 31.0, 31.4), None);
        assert_eq!(settle_position(31.0, 31.0, 30.6), None);
    }
}
