//! The video preview: a separate window with the picture of the original (or, without one, of the second track)
//! at the moment being heard while playing. Nothing else changes the picture: after playing it stays, and a still
//! at the position line is made only when the window opens or the file changes. See `video.rs` for the pictures.

use super::mpv_bridge::Active;
use super::video_aspect::{self, Aspect};
use super::PitchApp;
use crate::config::VideoDecoding;
use crate::video::{self, Frame, Platform, Spec, Stream};
use crate::ffmpeg::{self, VideoInfo};
use crate::i18n::{tr, trf};
use crossbeam_channel::Receiver;
use eframe::egui::{self, Color32, Key, Pos2, Rect, TextureHandle, TextureOptions, Vec2, ViewportBuilder, ViewportClass, ViewportCommand, ViewportId};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the sound waits for the first picture.
const FIRST_FRAME_WAIT: Duration = super::mpv_bridge::READY_WAIT;

/// Where a track's video stands.
enum Probe {
    None,
    Pending(Receiver<Result<Option<VideoInfo>, String>>),
    Done(Option<Arc<VideoInfo>>),
}

/// A video file of its own that takes the place of the original's video (see `ffmpeg::probe_video_external`).
struct External {
    path: PathBuf,
    info: Arc<VideoInfo>,
}

/// The file being probed after it was chosen as the external video.
type ExternalJob = Receiver<(PathBuf, Result<Option<VideoInfo>, String>)>;

/// The video that is shown: the file, its info and the track whose timeline its pictures follow.
pub(super) struct VideoSource {
    pub slot: usize,
    pub path: PathBuf,
    pub info: Arc<VideoInfo>,
}

/// The pictures of one file.
struct Runtime {
    slot: usize,
    info: Arc<VideoInfo>,
    spec: Spec,
    /// The picture of playing (one process; none while nothing plays).
    stream: Option<Stream>,
    /// A still wanted: the moment (timeline seconds; `None`: the position line when it is made). Made when
    /// the window opens, when the file changes and when playing was stopped before any picture came.
    still_wanted: Option<Option<f64>>,
    /// The still being made: a stream of one picture, and the picture it is for.
    still: Option<(Stream, i64)>,
    /// How long the last stream took to deliver its first picture (restarts skip ahead by that).
    startup: Duration,
}

impl Runtime {
    fn decoding(&self) -> VideoDecoding {
        self.spec.decoding
    }
}

/// What the window paints.
#[derive(Default)]
struct Shown {
    /// The picture (kept while the next one loads).
    frame: Option<Arc<Frame>>,
    /// The moment the picture is for (timeline seconds), for the text.
    moment: Option<f64>,
    /// Black: nothing to show at this moment (a gap, before 0, ...).
    black: bool,
    loading: bool,
    error: Option<String>,
}

pub(super) struct PlayWait {
    pub frames: Vec<[f32; 2]>,
    pub start: f64,
}

pub(super) struct VideoUi {
    probes: [Probe; 2],
    /// The external video of the original, once probed.
    external: Option<External>,
    external_job: Option<ExternalJob>,
    runtime: Option<Runtime>,
    shown: Shown,
    texture: Option<TextureHandle>,
    uploaded: Option<Arc<Frame>>,
    /// Size and position the window was created with (not changed while it exists, so egui sends no commands).
    created: Option<(Vec2, Option<Pos2>)>,
    icon: Option<Arc<egui::IconData>>,
    /// The timeline time a playing stream was started for, while the sound is not yet playing.
    pub(super) prepared_at: Option<(f64, Instant)>,
    /// The player in use this frame.
    pub(super) active: Active,
    aspect: Aspect,
    pub(super) play_wait: Option<PlayWait>,
    /// While a key press comes from the video window (the pointer there is not over the main picture).
    pub(super) keys_from_video: bool,
    #[cfg(debug_assertions)]
    pub(super) debug: DebugVideo,
}

impl VideoUi {
    pub fn new() -> Self {
        Self {
            probes: [Probe::None, Probe::None],
            external: None,
            external_job: None,
            runtime: None,
            shown: Shown::default(),
            texture: None,
            uploaded: None,
            created: None,
            icon: None,
            prepared_at: None,
            active: Active::None,
            aspect: Aspect::new(),
            play_wait: None,
            keys_from_video: false,
            #[cfg(debug_assertions)]
            debug: DebugVideo::new(),
        }
    }
}

/// Stopping makes a still of the start moment only when a playback was waiting for its first picture and the
/// window has no picture at all yet; otherwise the picture shown stays.
fn still_after_stop(had_stream: bool, has_picture: bool) -> bool {
    had_stream && !has_picture
}

/// The moment of a wanted still: the one it was asked for, else the position line when it is made.
fn still_moment(asked: Option<f64>, pos: f64) -> f64 {
    asked.unwrap_or(pos)
}

/// The track whose timeline the video follows: the original's with an external video, else the first track that
/// has video (the original's, then the second track's).
fn video_slot_of(external: bool, has_video: [bool; 2]) -> Option<usize> {
    if external { Some(0) } else { (0..2).find(|&s| has_video[s]) }
}

/// The text for the message bar when an external video was set.
fn external_text(path: &Path) -> String {
    trf!("Video for the preview: {file}", file = file_name(path))
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

const VIEWPORT: &str = "hdsync_video";

fn viewport_id() -> ViewportId {
    ViewportId::from_hash_of(VIEWPORT)
}

/// The largest rectangle with aspect ratio `aspect` (width / height) centred in `avail`.
pub fn letterbox(avail: Rect, aspect: f32) -> Rect {
    if !(aspect.is_finite() && aspect > 0.0) || avail.width() <= 0.0 || avail.height() <= 0.0 {
        return avail;
    }
    let (w, h) = if avail.width() / avail.height() > aspect { (avail.height() * aspect, avail.height()) } else { (avail.width(), avail.width() / aspect) };
    Rect::from_center_size(avail.center(), Vec2::new(w, h))
}

/// Whether a saved window position can be used: the window must overlap the area one screen around the main
/// window (the only screens known are the one the main window is on, and where it is). `root` is the main
/// window's outer rectangle and `screen` the size of its screen, both in the same unit as the position.
pub fn usable_position(pos: Pos2, size: Vec2, root: Option<Rect>, screen: Option<Vec2>) -> bool {
    let Some(root) = root else { return false };
    if !(pos.x.is_finite() && pos.y.is_finite()) {
        return false;
    }
    let screen = screen.filter(|s| s.x > 0.0 && s.y > 0.0).unwrap_or(Vec2::new(1920.0, 1080.0));
    let area = root.expand2(screen);
    // At least a corner of 100 x 50 must be in the area.
    let rect = Rect::from_min_size(pos, size);
    let overlap = rect.intersect(area);
    overlap.width() >= 100.0_f32.min(size.x) && overlap.height() >= 50.0_f32.min(size.y)
}

impl PitchApp {
    // ------------------------------------------------------------------------------------------ the files

    /// Starts looking for the video of the file in `slot` (in the background, so opening is not slower).
    pub(super) fn video_probe(&mut self, slot: usize) {
        self.vid.probes[slot] = Probe::None;
        let (Some(tools), Some(track)) = (self.tools.clone(), self.tracks[slot].as_ref()) else { return };
        let (path, audio) = (track.path.clone(), track.stream.audio_index);
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(ffmpeg::probe_video(&tools, &path, audio));
            ctx.request_repaint();
        });
        self.vid.probes[slot] = Probe::Pending(rx);
    }

    /// The tracks were swapped: their videos go with them; the external video belonged to the old original and is
    /// closed.
    pub(super) fn video_swap(&mut self) {
        self.vid.probes.swap(0, 1);
        if self.video_close_external() {
            self.info(tr("The external video was closed with the swap"));
        }
    }

    /// The file dialog of File > Open video for preview.
    pub(super) fn video_dialog(&mut self) {
        let mut dialog = rfd::FileDialog::new().set_title(tr("Open video for the preview")).add_filter(tr("Video"), super::VIDEO_EXTENSIONS).add_filter(tr("All files"), &["*"]);
        if !self.cfg.last_dir.is_empty() && Path::new(&self.cfg.last_dir).is_dir() {
            dialog = dialog.set_directory(&self.cfg.last_dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.video_choose(path);
        }
    }

    /// Probes `path` in the background; `video_poll_probes` makes it the external video when it has a picture.
    fn video_choose(&mut self, path: PathBuf) {
        let Some(tools) = self.tools.clone() else {
            self.error(tr("ffmpeg was not found, so files cannot be opened."));
            return;
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let result = ffmpeg::probe_video_external(&tools, &path);
            let _ = tx.send((path, result));
            ctx.request_repaint();
        });
        self.vid.external_job = Some(rx);
    }

    /// Takes in the answer of `video_choose`.
    fn video_poll_external(&mut self) {
        let Some(rx) = &self.vid.external_job else { return };
        let (path, result) = match rx.try_recv() {
            Ok(r) => r,
            Err(crossbeam_channel::TryRecvError::Empty) => return,
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                self.vid.external_job = None;
                return;
            }
        };
        self.vid.external_job = None;
        match result {
            Ok(Some(info)) => self.video_open_external(path, info),
            Ok(None) => self.error(trf!("{file}: no video stream in this file", file = path.display())),
            Err(e) => self.error(format!("{}: {e}", path.display())),
        }
    }

    /// Makes `path` the video of the preview in place of the original's own. The players switch over at once.
    pub(super) fn video_set_external(&mut self, path: PathBuf, info: VideoInfo) {
        if let Some(dir) = path.parent() {
            self.cfg.last_dir = dir.to_string_lossy().into_owned();
        }
        self.info(external_text(&path));
        self.vid.external = Some(External { path, info: Arc::new(info) });
    }

    /// The user opened `path` as the video: sets it and switches the preview on (a project's `video=` only sets it).
    pub(super) fn video_open_external(&mut self, path: PathBuf, info: VideoInfo) {
        self.video_set_external(path, info);
        if !self.cfg.video_preview {
            self.set_video_preview(true);
        }
    }

    /// Forgets the external video; false when there was none.
    pub(super) fn video_close_external(&mut self) -> bool {
        self.vid.external_job = None;
        self.vid.external.take().is_some()
    }

    /// The external video's file.
    pub(super) fn video_external_path(&self) -> Option<&Path> {
        self.vid.external.as_ref().map(|e| e.path.as_path())
    }

    /// The name of the external video's file, for the menus.
    pub(super) fn video_external_name(&self) -> Option<String> {
        self.video_external_path().map(file_name)
    }

    /// Forgets the video of `slot` (the track was closed).
    pub(super) fn video_forget(&mut self, slot: usize) {
        self.vid.probes[slot] = Probe::None;
    }

    fn video_poll_probes(&mut self) {
        self.video_poll_external();
        for slot in 0..2 {
            let Probe::Pending(rx) = &self.vid.probes[slot] else { continue };
            match rx.try_recv() {
                Ok(Ok(info)) => self.vid.probes[slot] = Probe::Done(info.map(Arc::new)),
                Ok(Err(e)) => {
                    crate::console::log(format!("video probe: {e}"));
                    self.vid.probes[slot] = Probe::Done(None);
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {}
                Err(crossbeam_channel::TryRecvError::Disconnected) => self.vid.probes[slot] = Probe::Done(None),
            }
        }
    }

    /// The built-in window has a video open (a file with video and the built-in player).
    pub(super) fn video_builtin_open(&self) -> bool {
        self.vid.runtime.is_some()
    }

    /// The video of `slot`, when there is one.
    pub(super) fn vid_info(&self, slot: usize) -> Option<Arc<VideoInfo>> {
        match &self.vid.probes[slot] {
            Probe::Done(Some(i)) => Some(i.clone()),
            _ => None,
        }
    }

    /// The video that is shown: the external one, else the original's, else the second track's.
    pub(super) fn video_source(&self) -> Option<VideoSource> {
        let has = |s: usize| matches!(self.vid.probes[s], Probe::Done(Some(_))) && self.tracks[s].is_some();
        let external = self.vid.external.as_ref().filter(|_| self.tracks[0].is_some());
        let slot = video_slot_of(external.is_some(), [has(0), has(1)])?;
        if let Some(e) = external {
            return Some(VideoSource { slot, path: e.path.clone(), info: e.info.clone() });
        }
        let info = self.vid_info(slot)?;
        Some(VideoSource { slot, path: self.tracks[slot].as_ref()?.path.clone(), info })
    }

    /// Some video can be shown.
    pub(super) fn video_available(&self) -> bool {
        self.video_source().is_some()
    }

    fn video_probing(&self) -> bool {
        self.vid.probes.iter().any(|p| matches!(p, Probe::Pending(_)))
    }

    /// V and the View menu: switches the window on or off.
    pub(super) fn set_video_preview(&mut self, on: bool) {
        if on && !self.video_available() {
            let text = if self.video_probing() { tr("Still looking for video in the open files.") } else { tr("No open file has video.") };
            self.info(text);
            return;
        }
        self.cfg.video_preview = on;
    }

    /// Makes the pictures match the setting and the files.
    fn video_sync_runtime(&mut self) {
        let want = if self.vid.active == Active::Builtin { self.video_source() } else { None };
        let same = match (&want, &self.vid.runtime) {
            (Some(w), Some(r)) => w.slot == r.slot && Arc::ptr_eq(&w.info, &r.info) && w.path == r.spec.path,
            (None, None) => true,
            _ => false,
        };
        if same {
            self.video_sync_decoding();
            return;
        }
        // Dropping stops the processes.
        self.vid.runtime = None;
        video::clear_in_use();
        self.vid.shown = Shown::default();
        self.vid.uploaded = None;
        self.vid.texture = None;
        let (Some(source), Some(tools)) = (want, self.tools.as_ref()) else { return };
        let (slot, info) = (source.slot, source.info);
        let spec = Spec { ffmpeg: tools.ffmpeg.clone(), path: source.path, info: info.clone(), out: video::out_size(&info), platform: Platform::current(), decoding: self.cfg.video_decoding, epoch: video::epoch() };
        self.vid.runtime = Some(Runtime { slot, info, spec, stream: None, still_wanted: Some(None), still: None, startup: Duration::ZERO });
    }

    /// The decoding setting changed while a video is open: what failed or was picked is forgotten, the picture is
    /// made again (a running stream restarts at the picture being shown).
    fn video_sync_decoding(&mut self) {
        let want = self.cfg.video_decoding;
        let moment = self.vid.shown.moment;
        let Some(rt) = self.vid.runtime.as_mut().filter(|r| r.decoding() != want) else { return };
        video::forget_decoders();
        rt.spec.decoding = want;
        rt.spec.epoch = video::epoch();
        // A new stream starts by itself while playing; a still is made again for the moment it was for.
        rt.stream = None;
        rt.still = None;
        rt.still_wanted = Some(moment);
        self.vid.shown.loading = true;
    }

    /// Source time of the picture at timeline time `t`.
    fn video_source_time(&self, t: f64) -> Option<f64> {
        let slot = self.vid.runtime.as_ref()?.slot;
        video::timeline_to_source(slot, t, &self.edit, self.cfg.stretch_mode, self.ratio)
    }

    // ------------------------------------------------------------------------------------------ playing

    /// A play key was pressed for a start at timeline time `start`: the pictures start streaming, and the sound
    /// waits for the first one.
    pub(super) fn video_prepare_play(&mut self, start: f64) {
        self.vid.play_wait = None;
        self.vid.prepared_at = None;
        if self.vid.active == Active::Mpv {
            self.mpv_prepare(start);
            self.vid.prepared_at = Some((start, Instant::now()));
            return;
        }
        self.video_sync_runtime();
        let ctx = self.ctx.clone();
        let src = self.video_source_time(start);
        let Some(rt) = self.vid.runtime.as_mut() else { return };
        rt.stream = None;
        rt.still = None;
        rt.still_wanted = None;
        let Some(first) = src.and_then(|s| video::frame_index(&rt.info, s)) else { return };
        let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
        rt.stream = Some(Stream::start(rt.spec.clone(), first, first, None, repaint));
        self.vid.prepared_at = Some((start, Instant::now()));
    }

    /// The sound is rendered: starts it now, or when the first picture is there (at most 3 s after the key).
    /// Returns true when it has to wait.
    pub(super) fn video_hold_sound(&mut self, frames: Vec<[f32; 2]>, start: f64) -> Option<(Vec<[f32; 2]>, f64)> {
        let waiting = self.vid.prepared_at.is_some() && (self.vid.runtime.as_ref().is_some_and(|r| r.stream.is_some()) || self.mpv_waiting());
        if !waiting {
            return Some((frames, start));
        }
        self.vid.play_wait = Some(PlayWait { frames, start });
        None
    }

    /// Called every frame: releases the sound that waits for the first picture.
    pub(super) fn video_poll_wait(&mut self) -> Option<(Vec<[f32; 2]>, f64)> {
        self.vid.play_wait.as_ref()?;
        let since = self.vid.prepared_at.map_or(Instant::now() - FIRST_FRAME_WAIT, |p| p.1);
        let ready = if self.vid.active == Active::Mpv { !self.mpv_waiting() } else { self.vid.runtime.as_mut().and_then(|r| r.stream.as_mut()).is_none_or(|s| s.ready()) };
        if ready || since.elapsed() > FIRST_FRAME_WAIT {
            let w = self.vid.play_wait.take()?;
            return Some((w.frames, w.start));
        }
        self.ctx.request_repaint_after(Duration::from_millis(20));
        None
    }

    /// Stop: the sound that waits and the picture stream go away. The picture shown stays; without one yet
    /// (stopped while waiting for the first), the still of the start moment is made.
    pub(super) fn video_stop(&mut self) {
        self.vid.play_wait = None;
        self.mpv_stop();
        let start = self.vid.prepared_at.take().map(|p| p.0);
        let has_picture = self.vid.shown.frame.is_some() || self.vid.shown.black;
        if let Some(rt) = self.vid.runtime.as_mut() {
            if still_after_stop(rt.stream.take().is_some(), has_picture) {
                rt.still_wanted = Some(start);
            }
        }
    }

    // ------------------------------------------------------------------------------------------ what to show

    /// Works out the picture of this moment. It follows the sound while playing; otherwise it only changes for the
    /// still of the window opening (or the file changing), see `Runtime::still_wanted`.
    fn video_tick(&mut self) {
        let playing = self.play_position().is_some();
        let preparing = self.play_rx.is_some() || self.vid.play_wait.is_some() || self.cont_preparing();
        let heard = if playing { self.player.as_ref().and_then(|p| p.heard_position()) } else { None };
        // Playing until stopped: the moment heard is the one the rendering says, not the start plus the time.
        let cont_t = if playing { self.cont_heard() } else { None };
        let ctx = self.ctx.clone();
        let (pos, play_start, prepared) = (self.pos, self.play_start, self.vid.prepared_at);
        let Some(rt) = self.vid.runtime.as_ref() else {
            self.vid.shown = Shown::default();
            return;
        };
        let streaming = playing || (preparing && rt.stream.is_some());
        // The moment of the picture: while playing the one being heard (a new play key while playing: the
        // pictures already follow the new start); for a still the one it was asked for.
        let t = match (playing, preparing, prepared) {
            (_, true, Some((start, _))) => Some(start),
            (true, _, _) => Some(cont_t.unwrap_or(play_start + heard.unwrap_or(0.0))),
            _ => None,
        };
        let src_of = |app: &Self, t: f64| app.video_source_time(t);
        if !streaming {
            // Nothing plays: the picture stays. Only a wanted still changes it.
            let wanted = self.vid.runtime.as_mut().and_then(|rt| rt.still_wanted.take());
            if let Some(at) = wanted {
                let moment = still_moment(at, pos);
                let idx = src_of(self, moment).and_then(|s| self.vid.runtime.as_ref().and_then(|rt| video::frame_index(&rt.info, s)));
                let sh = &mut self.vid.shown;
                sh.moment = Some(moment);
                sh.error = None;
                match idx {
                    None => {
                        sh.black = true;
                        sh.loading = false;
                    }
                    Some(idx) => {
                        sh.loading = true;
                        let rt = self.vid.runtime.as_mut().unwrap();
                        let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
                        rt.still = Some((Stream::start(rt.spec.clone(), idx, idx, Some(1), repaint), idx));
                    }
                }
            }
            let rt = self.vid.runtime.as_mut().unwrap();
            rt.stream = None;
            self.vid.prepared_at = None;
            if let Some((stream, idx)) = rt.still.as_mut() {
                let frame = stream.poll(*idx);
                let sh = &mut self.vid.shown;
                if let Some(f) = frame {
                    sh.frame = Some(f);
                    sh.black = false;
                    sh.loading = false;
                    rt.still = None;
                } else if stream.error.is_some() || stream.ended {
                    sh.error = stream.error.clone().or(Some(tr("no picture at this time").into()));
                    sh.loading = false;
                    rt.still = None;
                }
            }
            return;
        }
        let t = t.unwrap_or(pos);
        let src = src_of(self, t);
        let Some(rt) = self.vid.runtime.as_mut() else { return };
        // Playing shows its own pictures: a still that was wanted is not needed any more.
        rt.still = None;
        rt.still_wanted = None;
        let idx = src.and_then(|s| video::frame_index(&rt.info, s));
        let sh = &mut self.vid.shown;
        sh.moment = Some(t);
        sh.error = None;
        let Some(idx) = idx else {
            // Playing is in a gap (or before the start of the video): black.
            sh.black = true;
            sh.loading = false;
            return;
        };
        sh.black = false;
        let restart = rt.stream.as_ref().map(|s| playing && s.needs_restart(idx));
        if restart != Some(false) {
            let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
            // A restart of a stream that is behind starts where the sound will be when its first picture is there.
            let lead = if restart == Some(true) { video::restart_lead(rt.startup, video::fps_f64(&rt.info)) } else { 0 };
            rt.stream = Some(Stream::start(rt.spec.clone(), idx + lead, idx, None, repaint));
        }
        let stream = rt.stream.as_mut().unwrap();
        let frame = stream.poll(if playing { idx } else { i64::MIN });
        if let Some(d) = stream.startup {
            rt.startup = d;
        }
        if let Some(f) = frame {
            sh.frame = Some(f);
        }
        sh.error = stream.error.clone().filter(|_| sh.frame.is_none());
        sh.loading = sh.frame.is_none() && sh.error.is_none();
        #[cfg(debug_assertions)]
        if playing {
            self.debug_sync_sample(t, src);
        }
    }

    // ------------------------------------------------------------------------------------------ the window

    /// Called every frame of the main window: shows the video window while it is on.
    pub(super) fn video_window(&mut self, ctx: &egui::Context) {
        #[cfg(debug_assertions)]
        if let (true, Some(p), true) = (self.vid.debug.active() && self.vid.debug.mode.as_deref() != Some("bridge"), self.vid.debug.fixed_pos, !self.vid.debug.cont_ran) {
            self.pos = p;
        }
        #[cfg(debug_assertions)]
        self.debug_extvideo();
        self.video_poll_probes();
        self.mpv_search_poll();
        self.vid.active = self.video_pick_player();
        if self.vid.active == Active::Mpv {
            self.mpv_frame();
        } else {
            self.mpv_close();
        }
        self.video_sync_runtime();
        if self.vid.runtime.is_none() {
            // Off, on without a file with video (yet), or shown by mpv: no window; the next one is placed afresh.
            self.vid.created = None;
            self.vid.aspect.closed();
            #[cfg(debug_assertions)]
            self.debug_video(ctx);
            return;
        }
        self.video_tick();
        if self.vid.shown.loading || self.vid.play_wait.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        let zoom = ctx.zoom_factor();
        let (size, pos) = *self.vid.created.get_or_insert_with(|| {
            let size = Vec2::new(self.cfg.video_width, self.cfg.video_height);
            let pos = match (self.cfg.video_x, self.cfg.video_y) {
                (Some(x), Some(y)) => {
                    let (root, screen) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().monitor_size));
                    let root = root.map(|r| Rect::from_min_max(r.min * zoom, r.max * zoom));
                    let pos = Pos2::new(x, y);
                    usable_position(pos, size, root, screen.map(|s| s * zoom)).then_some(pos)
                }
                _ => None,
            };
            // The shape of the video: the width is kept, the height follows, and the window stays on the screen.
            let aspect = self.vid.runtime.as_ref().map(|r| video_aspect::display_aspect(&r.info));
            let screen = ctx.input(|i| i.viewport().monitor_size).map(|s| s * zoom);
            let size = aspect.map_or(size, |a| video_aspect::fit_size(size, a, screen, video_aspect::MIN_SIZE * zoom));
            (size, pos)
        });
        if self.vid.icon.is_none() {
            self.vid.icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon-256.png")).ok().map(Arc::new);
        }
        let mut builder = ViewportBuilder::default()
            .with_title("hdsync - video")
            .with_app_id("hdsync")
            // Stored in logical pixels; egui multiplies the builder's points by the zoom factor.
            .with_inner_size(size / zoom)
            .with_min_inner_size([160.0, 90.0])
            .with_resizable(true)
            .with_active(false);
        if let Some(p) = pos {
            builder = builder.with_position(Pos2::new(p.x / zoom, p.y / zoom));
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(icon) = &self.vid.icon {
            builder = builder.with_icon(icon.clone());
        }
        #[cfg(target_os = "macos")]
        {
            builder = builder.with_icon(egui::IconData::default());
        }
        let ctx = ctx.clone();
        ctx.clone().show_viewport_immediate(viewport_id(), builder, |ui, class| {
            self.video_viewport(ui, class);
        });
        #[cfg(debug_assertions)]
        self.debug_video(&ctx);
    }

    /// The content of the video window (also used when the window is embedded in the main one).
    fn video_viewport(&mut self, ui: &mut egui::Ui, class: ViewportClass) {
        let ctx = ui.ctx().clone();
        if class != ViewportClass::EmbeddedWindow {
            // Closing the window only switches the preview off.
            if ctx.input(|i| i.viewport().close_requested()) {
                self.cfg.video_preview = false;
                self.vid.aspect.closed();
                return;
            }
            self.video_keys(&ctx);
            let aspect = self.vid.runtime.as_ref().map(|r| video_aspect::display_aspect(&r.info));
            self.vid.aspect.update(&ctx, aspect);
            self.video_save_geometry(&ctx);
        }
        let shown = &self.vid.shown;
        // Upload the picture only when it changed.
        if let Some(f) = shown.frame.clone() {
            if !self.vid.uploaded.as_ref().is_some_and(|u| Arc::ptr_eq(u, &f)) {
                upload_picture(&ctx, &mut self.vid.texture, &f, upload_mode());
                self.vid.uploaded = Some(f);
            }
        }
        let shown = &self.vid.shown;
        let mut toggle_full = false;
        // Dragging the picture moves the window (the system does it, like a title bar drag): only in the
        // window of its own and not in full screen.
        let movable = class != ViewportClass::EmbeddedWindow && !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| {
            let rect = ui.max_rect();
            let action = video_panel_action(ui, rect, movable);
            toggle_full = action.toggle_full;
            if action.start_drag {
                // The button release of the press may never arrive (the system took the mouse): egui then
                // thinks the button is down until the next press, which sets the state right again.
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
            let painter = ui.painter_at(rect);
            if let (Some(tex), Some(f), false) = (self.vid.texture.as_ref(), self.vid.uploaded.as_ref(), shown.black) {
                let r = letterbox(rect, f.width as f32 / f.height as f32);
                painter.image(tex.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            }
            let text = match (&shown.error, shown.moment) {
                (Some(e), _) => Some(trf!("No picture: {error}", error = e)),
                (None, Some(t)) if shown.loading => Some(trf!("{time} s \u{b7} loading", time = format!("{t:.3}"))),
                _ => None,
            };
            if let Some(text) = text {
                let font = egui::FontId::proportional(12.0);
                let galley = painter.layout(text, font, Color32::from_gray(225), (rect.width() - 16.0).max(40.0));
                let r = Rect::from_min_size(rect.min + Vec2::splat(6.0), galley.size() + Vec2::new(8.0, 4.0));
                painter.rect_filled(r, 3.0, Color32::from_black_alpha(170));
                painter.galley(r.min + Vec2::new(4.0, 2.0), galley, Color32::from_gray(225));
            }
        });
        if toggle_full {
            self.video_toggle_fullscreen(&ctx);
        }
    }

    fn video_toggle_fullscreen(&mut self, ctx: &egui::Context) {
        let full = ctx.input(|i| i.viewport().fullscreen).unwrap_or(false);
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!full));
    }

    /// Keys of the video window: F11 and Esc for full screen, and all the keys of the main window.
    fn video_keys(&mut self, ctx: &egui::Context) {
        let full = ctx.input(|i| i.viewport().fullscreen).unwrap_or(false);
        if ctx.input(|i| i.key_pressed(Key::F11)) {
            self.video_toggle_fullscreen(ctx);
        }
        if full && ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape));
        }
        self.vid.keys_from_video = true;
        self.handle_keys(ctx);
        self.vid.keys_from_video = false;
    }

    /// Remembers the size and position of the window (not in full screen).
    fn video_save_geometry(&mut self, ctx: &egui::Context) {
        let zoom = ctx.zoom_factor();
        let (inner, outer, full, min) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.outer_rect, v.fullscreen.unwrap_or(false), v.minimized.unwrap_or(false))
        });
        if full || min {
            return;
        }
        if let Some(r) = inner.filter(|r| r.width() > 50.0 && r.height() > 30.0) {
            self.cfg.video_width = (r.width() * zoom).round();
            self.cfg.video_height = (r.height() * zoom).round();
        }
        if let Some(r) = outer {
            (self.cfg.video_x, self.cfg.video_y) = (Some((r.min.x * zoom).round()), Some((r.min.y * zoom).round()));
        }
    }

}

/// What the mouse did on the picture of the video window.
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
struct PanelAction {
    toggle_full: bool,
    start_drag: bool,
}

/// The mouse on the whole content of the video window: a double click is full screen; when `movable` a drag with
/// the primary button (once egui sees it as a drag) asks for the system's window move.
fn video_panel_action(ui: &mut egui::Ui, rect: Rect, movable: bool) -> PanelAction {
    let sense = if movable { egui::Sense::click_and_drag() } else { egui::Sense::click() };
    let response = ui.allocate_rect(rect, sense);
    PanelAction { toggle_full: response.double_clicked(), start_drag: movable && response.drag_started_by(egui::PointerButton::Primary) }
}

// ---------------------------------------------------------------------------------------------- the texture

/// How a picture gets to the graphics card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UploadMode {
    /// Update the one texture in place (`set_partial`); otherwise `set` of the whole texture, which makes
    /// egui-wgpu create a new GPU texture for every picture.
    partial: bool,
    /// Lift pure black to (1, 1, 1), see [`picture_image`].
    lift: bool,
}

/// Debug builds: HDSYNC_DEBUG_TEXTURE = "set" (new texture per picture, no lift), "partial" (in place, no lift),
/// "lift" (new texture per picture, with lift); anything else: in place and lifted. For an A/B test of the wrong
/// colours of black blocks on Windows (DX12); may be removed later.
#[cfg(debug_assertions)]
fn upload_mode_from(value: Option<&str>) -> UploadMode {
    match value {
        Some("set") => UploadMode { partial: false, lift: false },
        Some("partial") => UploadMode { partial: true, lift: false },
        Some("lift") => UploadMode { partial: false, lift: true },
        _ => UploadMode { partial: true, lift: true },
    }
}

fn upload_mode() -> UploadMode {
    #[cfg(debug_assertions)]
    {
        static MODE: std::sync::OnceLock<UploadMode> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| upload_mode_from(std::env::var("HDSYNC_DEBUG_TEXTURE").ok().as_deref()))
    }
    #[cfg(not(debug_assertions))]
    UploadMode { partial: true, lift: true }
}

/// The rgb24 picture as an image for the texture. With `lift`, pure black (0, 0, 0) becomes (1, 1, 1): the
/// difference is invisible, and no block of the picture then equals the clear colour the driver's colour
/// compression (fast clear) treats specially (completely black 8x8 blocks were drawn in a wrong solid colour
/// with DX12 on Intel graphics).
fn picture_image(size: [usize; 2], rgb: &[u8], lift: bool) -> egui::ColorImage {
    let pixels = rgb
        .chunks_exact(3)
        .map(|p| if lift && p == [0, 0, 0] { Color32::from_rgb(1, 1, 1) } else { Color32::from_rgb(p[0], p[1], p[2]) })
        .collect();
    egui::ColorImage::new(size, pixels)
}

/// Puts the picture in the texture. The texture is created once per picture size and then updated in place, so
/// the panel always has a picture to paint (no frame between two pictures without one).
fn upload_picture(ctx: &egui::Context, texture: &mut Option<TextureHandle>, f: &Frame, mode: UploadMode) {
    let size = [f.width as usize, f.height as usize];
    let image = picture_image(size, &f.rgb, mode.lift);
    match texture {
        Some(t) if t.resolution() == size => {
            if mode.partial {
                t.set_partial([0, 0], image, TextureOptions::LINEAR);
            } else {
                t.set(image, TextureOptions::LINEAR);
            }
        }
        slot => *slot = Some(ctx.load_texture("video", image, TextureOptions::LINEAR)),
    }
}

// ---------------------------------------------------------------------------------------------- debug hooks

/// Debug builds only: HDSYNC_DEBUG_VIDEO=still takes a screenshot of the video window once its picture is
/// there; HDSYNC_DEBUG_VIDEO=play:SECONDS plays the first SECONDS from the position, logs how far the shown
/// picture is from the heard moment, then takes the screenshot. The screenshot goes to HDSYNC_DEBUG_SCREENSHOT.
#[cfg(debug_assertions)]
pub(super) struct DebugVideo {
    mode: Option<String>,
    started_play: Option<Instant>,
    shot_requested: bool,
    /// Shown minus heard source time of every tick while playing.
    diffs: Vec<f64>,
    first_picture: Option<Instant>,
    created: Instant,
    /// HDSYNC_DEBUG_POS: kept as the position while a debug hook runs (a stray mouse wheel on the main window
    /// would otherwise move it).
    fixed_pos: Option<f64>,
    /// The continuous playback was started by the hook (the position line is then left alone).
    cont_ran: bool,
    /// play:SECS:stop: when playing was stopped, and the picture index shown then.
    stopped: Option<(Instant, Option<i64>)>,
    /// The last line saying what the hook waits for.
    last_beat: Instant,
    /// HDSYNC_DEBUG_EXTVIDEO: the external video to set once the original is open.
    ext_video: Option<PathBuf>,
    /// `bridge` mode: the scripted user of mpv.
    pub(super) script: super::mpv_bridge::debug::Script,
}

#[cfg(debug_assertions)]
impl DebugVideo {
    fn new() -> Self {
        Self {
            mode: std::env::var("HDSYNC_DEBUG_VIDEO").ok(),
            started_play: None,
            shot_requested: false,
            diffs: Vec::new(),
            first_picture: None,
            created: Instant::now(),
            fixed_pos: std::env::var("HDSYNC_DEBUG_POS").ok().and_then(|v| v.parse().ok()),
            cont_ran: false,
            stopped: None,
            last_beat: Instant::now(),
            ext_video: std::env::var_os("HDSYNC_DEBUG_EXTVIDEO").map(PathBuf::from),
            script: Default::default(),
        }
    }

    pub fn active(&self) -> bool {
        self.mode.is_some()
    }
}

/// Threads of this process (Linux), for the debug runs.
#[cfg(debug_assertions)]
fn debug_threads() -> String {
    let names: Vec<String> = std::fs::read_dir("/proc/self/task")
        .map(|d| d.flatten().filter_map(|e| std::fs::read_to_string(e.path().join("comm")).ok()).collect())
        .unwrap_or_default();
    let cont = names.iter().filter(|n| n.starts_with("hdsync-continu")).count();
    format!("{} (of them hdsync-continuous: {cont})", names.len())
}

#[cfg(debug_assertions)]
impl PitchApp {
    /// Turns the preview on at the start (HDSYNC_DEBUG_VIDEO).
    pub(super) fn debug_video_active(&self) -> bool {
        self.vid.debug.active()
    }

    pub(super) fn debug_video_init(&mut self) {
        if self.vid.debug.active() {
            self.cfg.video_preview = true;
            // The hook must not depend on one repaint request being delivered: a ticker asks for a frame every
            // 100 ms for as long as the program runs.
            let ctx = self.ctx.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_millis(100));
                ctx.request_repaint_of(ViewportId::ROOT);
            });
        }
    }

    /// The first picture is there: the built-in window's picture, or mpv with its first picture and idle.
    fn debug_picture_ready(&self) -> bool {
        match self.vid.active {
            Active::Mpv => self.debug_mpv_ready(),
            Active::Builtin => self.vid.shown.frame.is_some() && !self.vid.shown.loading,
            Active::None => false,
        }
    }

    fn debug_sync_sample(&mut self, timeline: f64, src: Option<f64>) {
        let (Some(rt), Some(src)) = (self.vid.runtime.as_ref(), src) else { return };
        let Some(f) = self.vid.shown.frame.as_ref().filter(|_| !self.vid.shown.black) else { return };
        let shown = video::frame_source_time(&rt.info, f.index);
        let _ = timeline;
        self.vid.debug.diffs.push(shown - src);
    }

    /// HDSYNC_DEBUG_EXTVIDEO: sets the external video as soon as the files given on the command line are open.
    fn debug_extvideo(&mut self) {
        if self.vid.debug.ext_video.is_some() && self.tracks[0].is_some() && !self.opening_busy() {
            if let Some(path) = self.vid.debug.ext_video.take() {
                self.video_choose(path);
            }
        }
    }

    /// The hook's external video is still to come.
    fn debug_extvideo_pending(&self) -> bool {
        self.vid.debug.ext_video.is_some() || self.vid.external_job.is_some()
    }

    fn debug_video(&mut self, ctx: &egui::Context) {
        let Some(mode) = self.vid.debug.mode.clone() else { return };
        // cont:SECS plays until stopped for SECS seconds (then as play:SECS:stop).
        let (mode, is_cont) = match mode.strip_prefix("cont:") {
            Some(r) => (format!("play:{r}:stop"), true),
            None => (mode, false),
        };
        let loaded = !self.opening_busy() && !self.debug_extvideo_pending() && self.tracks.iter().flatten().all(|t| t.progress.as_ref().is_none_or(|p| p.is_finished()));
        let ready = loaded && self.debug_picture_ready();
        if ready && self.vid.debug.first_picture.is_none() {
            self.vid.debug.first_picture = Some(Instant::now());
            let player = if self.vid.active == Active::Mpv { "mpv" } else { "built-in" };
            println!("video debug: first picture ({player}) {:.2} s after start", self.vid.debug.created.elapsed().as_secs_f64());
        }
        if self.vid.debug.last_beat.elapsed() > Duration::from_secs(3) {
            self.vid.debug.last_beat = Instant::now();
            println!(
                "video debug: waiting: loaded {loaded}, player {:?}, picture {}, play started {}, position line {:.3}, playing {}",
                self.vid.active,
                ready || self.vid.debug.first_picture.is_some(),
                self.vid.debug.started_play.is_some(),
                self.pos,
                self.preparing_or_playing()
            );
        }
        let Some(first) = self.vid.debug.first_picture else {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        if mode == "bridge" {
            if first.elapsed() > Duration::from_millis(500) && self.debug_bridge(ctx) {
                for l in self.debug_mpv_report() {
                    println!("video debug (mpv): {l}");
                }
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(30));
            }
            return;
        }
        let mut take_shot = false;
        let stop_after = mode.strip_prefix("play:").filter(|r| r.ends_with(":stop")).and_then(|r| r.trim_end_matches(":stop").parse::<f64>().ok());
        if let Some(secs) = mode.strip_prefix("play:").map(|r| r.trim_end_matches(":stop")).and_then(|s| s.parse::<f64>().ok()) {
            match self.vid.debug.started_play {
                None if first.elapsed() > Duration::from_millis(800) => {
                    self.cfg.play_seconds = if stop_after.is_some() { 60.0 } else { secs };
                    self.vid.debug.started_play = Some(Instant::now());
                    let which = crate::playback::Which::Original;
                    if is_cont {
                        // Both tracks (the same file), mixed.
                        self.cfg.play_mode = crate::config::PlayMode::Both;
                        println!("video debug: threads before playing {}", debug_threads());
                        println!("video debug: starts at player clock {:?}", self.player.as_ref().map(|p| p.clock()));
                        self.vid.debug.cont_ran = true;
                        self.play_continuous();
                    } else {
                        self.play(which);
                    }
                    if self.player.is_none() && !self.sound.waiting() {
                        eprintln!("debug video: no audio output, cannot play");
                        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
                    }
                }
                Some(t0) if stop_after.is_some() => {
                    let shown_index = self.vid.shown.frame.as_ref().map(|f| f.index);
                    match self.vid.debug.stopped {
                        None if t0.elapsed().as_secs_f64() > secs => {
                            println!("video debug: playing, position line {:.3}, threads {}, underruns {:?}, player clock {:?}, callbacks (longest, longest gap ms) {:?}, device dropouts: {}", self.pos, debug_threads(), self.player.as_ref().map(|p| p.underruns()), self.player.as_ref().map(|p| p.clock()), self.player.as_ref().map(|p| p.callback_times()), self.player.as_ref().map_or("none".to_string(), |p| { let (n, ms) = p.device_dropouts(); format!("{n}, {ms:.0} ms") }));
                            self.stop_play();
                            self.vid.debug.stopped = Some((Instant::now(), shown_index));
                            println!("video debug: stopped at position line {:.3}; picture index {shown_index:?}", self.pos);
                        }
                        Some((at, idx)) if at.elapsed() > Duration::from_millis(2000) && !self.vid.debug.shot_requested => {
                            println!("video debug: 2 s after stopping: picture index {shown_index:?} (at stop {idx:?}), playing {}, position line {:.3}, threads {}, cont {}", self.play_position().is_some(), self.pos, debug_threads(), self.cont.is_some());
                            if let Some((last, paused)) = self.debug_mpv_state() {
                                println!("video debug (mpv): 2 s after stopping mpv shows {last:?} (mpv time), paused {paused:?}, position line {:.3}", self.pos);
                            }
                            let d = std::mem::take(&mut self.vid.debug.diffs);
                            if !d.is_empty() {
                                let mean = d.iter().sum::<f64>() / d.len() as f64;
                                let max_abs = d.iter().fold(0f64, |m, x| m.max(x.abs()));
                                println!("video sync (shown minus heard, ms): samples {} mean {:.1} max|d| {:.1}", d.len(), mean * 1000.0, max_abs * 1000.0);
                            }
                            take_shot = true;
                        }
                        _ => ctx.request_repaint_after(Duration::from_millis(100)),
                    }
                }
                Some(t0) => {
                    let still_going = self.play_position().is_some() || self.play_rx.is_some() || self.vid.play_wait.is_some() || self.sound.waiting();
                    if !still_going && t0.elapsed() > Duration::from_millis(500) && !self.vid.debug.shot_requested {
                        let d = std::mem::take(&mut self.vid.debug.diffs);
                        if !d.is_empty() {
                            let max_abs = d.iter().fold(0f64, |m, x| m.max(x.abs()));
                            let min = d.iter().cloned().fold(f64::MAX, f64::min);
                            let max = d.iter().cloned().fold(f64::MIN, f64::max);
                            let mean = d.iter().sum::<f64>() / d.len() as f64;
                            let mean_abs = d.iter().map(|x| x.abs()).sum::<f64>() / d.len() as f64;
                            println!(
                                "video sync (shown picture time minus heard time, ms): samples {} mean {:.1} mean|d| {:.1} min {:.1} max {:.1} max|d| {:.1}",
                                d.len(),
                                mean * 1000.0,
                                mean_abs * 1000.0,
                                min * 1000.0,
                                max * 1000.0,
                                max_abs * 1000.0
                            );
                        }
                        take_shot = true;
                    } else {
                        ctx.request_repaint_after(Duration::from_millis(100));
                    }
                }
                None => ctx.request_repaint_after(Duration::from_millis(100)),
            }
        } else if first.elapsed() > Duration::from_millis(800) {
            take_shot = true;
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if take_shot && !self.vid.debug.shot_requested && self.vid.active == Active::Mpv {
            // mpv's own window cannot be captured from here.
            self.vid.debug.shot_requested = true;
            for l in self.debug_mpv_report() {
                println!("video debug (mpv): {l}");
            }
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
            return;
        }
        if take_shot && !self.vid.debug.shot_requested {
            self.vid.debug.shot_requested = true;
            let Some(path) = std::env::var_os("HDSYNC_DEBUG_SCREENSHOT").map(PathBuf::from) else {
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
                return;
            };
            // The picture itself at its own size, to read the counter in it.
            if let Some(f) = self.vid.shown.frame.as_ref() {
                if let Some(img) = image::RgbImage::from_raw(f.width, f.height, f.rgb.clone()) {
                    let _ = img.save(path.with_extension("frame.png"));
                }
                let t = self.vid.shown.moment;
                let expected = t.and_then(|t| self.video_source_time(t)).zip(self.vid.runtime.as_ref()).and_then(|(s, rt)| video::frame_index(&rt.info, s));
                println!("video debug: timeline time {t:?}, expected index {expected:?}, shown picture index {}", f.index);
            }
            let repaint = ctx.clone();
            ctx.send_viewport_cmd_to(
                viewport_id(),
                ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                    let rgba = img.as_raw().to_vec();
                    if let Some(out) = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, rgba) {
                        if let Err(e) = out.save(&path) {
                            eprintln!("screenshot failed: {e}");
                        }
                    }
                    repaint.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
                    repaint.request_repaint();
                })),
            );
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_is_lifted_and_nothing_else_changes() {
        let rgb = [0, 0, 0, 0, 0, 1, 255, 255, 255, 0, 0, 0, 10, 0, 0, 0, 9, 0];
        let lifted = picture_image([3, 2], &rgb, true);
        let plain = picture_image([3, 2], &rgb, false);
        let px = |i: &egui::ColorImage| i.pixels().iter().map(|c| [c.r(), c.g(), c.b(), c.a()]).collect::<Vec<_>>();
        assert_eq!(px(&plain), [[0, 0, 0, 255], [0, 0, 1, 255], [255, 255, 255, 255], [0, 0, 0, 255], [10, 0, 0, 255], [0, 9, 0, 255]]);
        assert_eq!(px(&lifted), [[1, 1, 1, 255], [0, 0, 1, 255], [255, 255, 255, 255], [1, 1, 1, 255], [10, 0, 0, 255], [0, 9, 0, 255]]);
        assert_eq!(lifted.resolution(), [3, 2]);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn texture_test_modes() {
        let m = |p, l| UploadMode { partial: p, lift: l };
        assert_eq!(upload_mode_from(Some("set")), m(false, false));
        assert_eq!(upload_mode_from(Some("partial")), m(true, false));
        assert_eq!(upload_mode_from(Some("lift")), m(false, true));
        assert_eq!(upload_mode_from(None), m(true, true));
        assert_eq!(upload_mode_from(Some("x")), m(true, true));
    }

    #[test]
    fn the_external_video_takes_the_place_of_the_originals() {
        assert_eq!(video_slot_of(true, [false, true]), Some(0));
        assert_eq!(video_slot_of(true, [true, true]), Some(0));
        assert_eq!(video_slot_of(false, [true, true]), Some(0));
        assert_eq!(video_slot_of(false, [false, true]), Some(1));
        assert_eq!(video_slot_of(false, [false, false]), None);
        assert_eq!(external_text(Path::new("/x/y/a.mkv")), "Video for the preview: a.mkv");
    }

    #[test]
    fn rest_rules_of_the_picture() {
        // Stopped while waiting for the first picture: a still only when the window has no picture yet.
        assert!(still_after_stop(true, false));
        assert!(!still_after_stop(true, true));
        // Nothing was started (a start in black, or a stop with nothing playing): nothing is made.
        assert!(!still_after_stop(false, false));
        assert!(!still_after_stop(false, true));
        // The still is for the start moment when there is one, else for the position line of that time.
        assert_eq!(still_moment(Some(12.5), 3.0), 12.5);
        assert_eq!(still_moment(None, 3.0), 3.0);
    }

    #[test]
    fn picture_is_letterboxed_in_the_window() {
        let avail = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        // 16:9 in a 4:3 window: full width, bars above and below.
        let r = letterbox(avail, 16.0 / 9.0);
        assert!((r.width() - 800.0).abs() < 1e-3 && (r.height() - 450.0).abs() < 1e-3);
        assert!((r.center().y - 300.0).abs() < 1e-3);
        // 4:3 in a wide window: full height, bars at the sides.
        let wide = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(1600.0, 600.0));
        let r = letterbox(wide, 4.0 / 3.0);
        assert!((r.height() - 600.0).abs() < 1e-3 && (r.width() - 800.0).abs() < 1e-3);
        assert!((r.center().x - 810.0).abs() < 1e-3);
        // Bad aspect ratios fill the area.
        assert_eq!(letterbox(avail, 0.0), avail);
    }

    #[test]
    fn saved_position_must_be_near_the_main_window() {
        let root = Rect::from_min_size(Pos2::new(100.0, 100.0), Vec2::new(1400.0, 820.0));
        let screen = Some(Vec2::new(1920.0, 1080.0));
        let size = Vec2::new(640.0, 360.0);
        // On the main window's screen, and on a screen next to it.
        assert!(usable_position(Pos2::new(200.0, 200.0), size, Some(root), screen));
        assert!(usable_position(Pos2::new(2000.0, 100.0), size, Some(root), screen));
        assert!(usable_position(Pos2::new(-1500.0, 100.0), size, Some(root), screen));
        // Far off all screens (a monitor that was unplugged).
        assert!(!usable_position(Pos2::new(9000.0, 100.0), size, Some(root), screen));
        assert!(!usable_position(Pos2::new(100.0, -5000.0), size, Some(root), screen));
        assert!(!usable_position(Pos2::new(f32::NAN, 0.0), size, Some(root), screen));
        // Where the system does not report window positions (Wayland): never.
        assert!(!usable_position(Pos2::new(200.0, 200.0), size, None, screen));
    }

    // The mouse on the picture, headless: a context fed with real pointer events.
    mod panel {
        use super::super::*;
        use egui::{Event, Modifiers, PointerButton};

        struct Mouse {
            ctx: egui::Context,
            time: f64,
            movable: bool,
        }

        impl Mouse {
            fn new(movable: bool) -> Self {
                let mut m = Mouse { ctx: egui::Context::default(), time: 0.0, movable };
                m.frame(vec![]);
                m
            }

            fn frame(&mut self, events: Vec<Event>) -> PanelAction {
                self.time += 0.05;
                let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0))), time: Some(self.time), events, ..Default::default() };
                let mut action = PanelAction::default();
                let movable = self.movable;
                let mut out = self.ctx.run_ui(raw, |ui| {
                    let rect = ui.max_rect();
                    action = video_panel_action(ui, rect, movable);
                });
                out.textures_delta.clear();
                action
            }

            /// All the actions of the frames of a gesture, summed.
            fn run(&mut self, steps: Vec<Vec<Event>>) -> (usize, usize) {
                let (mut full, mut drag) = (0, 0);
                for events in steps {
                    let a = self.frame(events);
                    full += a.toggle_full as usize;
                    drag += a.start_drag as usize;
                }
                (full, drag)
            }
        }

        const P: Pos2 = Pos2::new(100.0, 100.0);
        const Q: Pos2 = Pos2::new(160.0, 110.0);

        fn press(pos: Pos2, b: PointerButton) -> Vec<Event> {
            vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: b, pressed: true, modifiers: Modifiers::NONE }]
        }
        fn release(pos: Pos2, b: PointerButton) -> Vec<Event> {
            vec![Event::PointerButton { pos, button: b, pressed: false, modifiers: Modifiers::NONE }]
        }
        fn moved(pos: Pos2) -> Vec<Event> {
            vec![Event::PointerMoved(pos)]
        }
        const L: PointerButton = PointerButton::Primary;

        #[test]
        fn a_drag_starts_the_window_move_once() {
            let mut m = Mouse::new(true);
            let steps = vec![press(P, L), moved(Pos2::new(104.0, 100.0)), moved(Q), moved(Pos2::new(220.0, 130.0)), moved(Pos2::new(260.0, 140.0)), release(Pos2::new(260.0, 140.0), L), vec![]];
            assert_eq!(m.run(steps), (0, 1));
        }

        #[test]
        fn a_click_does_nothing_and_a_double_click_is_full_screen() {
            let mut m = Mouse::new(true);
            assert_eq!(m.run(vec![press(P, L), release(P, L), vec![]]), (0, 0));
            let mut m = Mouse::new(true);
            assert_eq!(m.run(vec![press(P, L), release(P, L), press(P, L), release(P, L), vec![]]), (1, 0));
        }

        #[test]
        fn no_move_in_full_screen_or_embedded_or_with_other_buttons() {
            let mut m = Mouse::new(false);
            assert_eq!(m.run(vec![press(P, L), moved(Q), moved(Pos2::new(220.0, 130.0)), release(Pos2::new(220.0, 130.0), L)]), (0, 0));
            for b in [PointerButton::Secondary, PointerButton::Middle] {
                let mut m = Mouse::new(true);
                assert_eq!(m.run(vec![press(P, b), moved(Q), moved(Pos2::new(220.0, 130.0)), release(Pos2::new(220.0, 130.0), b)]), (0, 0));
            }
        }

        #[test]
        fn a_double_click_after_a_drag_works_with_or_without_the_release() {
            for released in [true, false] {
                let mut m = Mouse::new(true);
                let mut steps = vec![press(P, L), moved(Q), moved(Pos2::new(220.0, 130.0))];
                if released {
                    steps.push(release(Pos2::new(220.0, 130.0), L));
                }
                assert_eq!(m.run(steps), (0, 1), "released {released}");
                // Time passes; then the user double clicks (the window moved, so the pointer is elsewhere).
                m.time += 2.0;
                let at = Pos2::new(50.0, 50.0);
                let (full, drag) = m.run(vec![press(at, L), release(at, L), press(at, L), release(at, L), vec![]]);
                assert_eq!((full, drag), (1, 0), "released {released}");
                // And the next drag starts a move again.
                m.time += 2.0;
                assert_eq!(m.run(vec![press(P, L), moved(Q), moved(Pos2::new(220.0, 130.0)), release(Pos2::new(220.0, 130.0), L)]), (0, 1), "released {released}");
            }
        }
    }
}
