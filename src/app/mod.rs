use crate::config::{ColorScheme, Config, FontChoice, PlayMode, StretchMode, Theme, ToolsMode};
use crate::cut::{Edit, OriginalFx, Place};
use crate::export::{self, FillDownmix};
use crate::project;
use crate::playback::{self, Which};
use crate::ffmpeg::{self, AudioStream, Tools};
use crate::history::{History, Kind as EditKind};
use crate::i18n::{self, tr, tr_mark, trf, Lang};
use crate::icons;
use crate::render::{self, Renderer, View};
use crate::pitch;
use crate::search;
use crate::source::{self, FileId, PcmSource, Progress, SampleSource};
use crate::spectrum::{self, ColumnCache};
use crate::update;
use crate::fps;
use crate::match_fx;
use crossbeam_channel::Receiver;
use eframe::egui::{self, Key, Rect, TextureHandle, TextureOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod canvas;
mod changelog;
mod colors;
mod continuous;
mod frame_edit;
mod gaps;
mod input;
mod menus;
mod mpv_bridge;
mod opening;
mod pending;
mod saved;
mod shown;
mod tools_window;
mod video_aspect;
mod video_window;
mod windows;

use canvas::{freq_window, step_seconds};

/// The later of the two tracks' ends; an unknown end (`None`) is ignored.
fn timeline_end(orig: Option<f64>, second_end: Option<f64>) -> Option<f64> {
    match (orig, second_end) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}
use changelog::{LatestRelease, fetch_all, update_version};
use frame_edit::FrameGridState;
use opening::Opening;
use video_window::VideoUi;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const MEDIA_EXTENSIONS: &[&str] = &[
    "ac3", "eac3", "ec3", "dts", "dtshd", "thd", "mlp", "truehd", "wav", "w64", "flac", "mka", "mkv", "mp4", "m4a",
    "mov", "ts", "m2ts", "mts", "vob", "mpg", "mpeg", "avi", "aac", "mp3", "mp2", "opus", "ogg", "wv", "aiff", "aif",
    "webm", "m4v", "wmv", "h264", "264", "hevc", "h265",
];

/// The files of the File > Open video for preview dialog.
const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "mov", "webm", "avi", "ts", "m2ts", "mts", "vob", "mpg", "mpeg", "wmv", "flv", "264", "h264",
    "avc", "265", "h265", "hevc", "ivf", "obu", "y4m",
];

struct Track {
    path: PathBuf,
    /// The file's identity for the cache name, taken when it was opened (see `source::FileId`).
    id: FileId,
    name: String,
    stream: AudioStream,
    source: Arc<dyn SampleSource>,
    progress: Option<Arc<Progress>>,
    /// What the original was brought to before the mono mixdown (None: mixed down directly).
    matched: Option<source::MatchTo>,
    /// The original waits for the downmix choice: `source` is an empty placeholder and nothing is decoded.
    awaiting_downmix: bool,
}

/// How the original (the first track) is decoded.
#[derive(Debug, PartialEq)]
enum OriginalPlan {
    /// Direct mono mixdown.
    Direct,
    /// More channels than the second track and a Dolby matrix exists, but nothing was chosen yet.
    Ask,
    Match(source::MatchTo),
}

fn plan_original(orig: &AudioStream, dub: Option<&AudioStream>, choice: Option<FillDownmix>) -> OriginalPlan {
    let Some(dub) = dub else { return OriginalPlan::Direct };
    if orig.channels == 0 || dub.channels == 0 || orig.channels == dub.channels {
        return OriginalPlan::Direct;
    }
    let dolby = export::dolby_pan(&orig.layout, dub.channels as usize).is_some();
    if orig.channels > dub.channels && dolby && choice.is_none() {
        return OriginalPlan::Ask;
    }
    let downmix = if dolby && choice == Some(FillDownmix::Dolby) { FillDownmix::Dolby } else { FillDownmix::Ffmpeg };
    OriginalPlan::Match(source::MatchTo { channels: dub.channels, layout: dub.layout.clone(), downmix })
}

impl OriginalPlan {
    /// The decode to run (None: direct mixdown) and whether to wait for the downmix choice instead.
    fn decode(self) -> (Option<source::MatchTo>, bool) {
        match self {
            OriginalPlan::Direct => (None, false),
            OriginalPlan::Ask => (None, true),
            OriginalPlan::Match(m) => (Some(m), false),
        }
    }
}

impl Track {
    fn duration(&self) -> Option<f64> {
        match self.source.len() {
            Some(len) if len > 0 => Some(len as f64 / self.source.rate() as f64),
            _ => self.stream.duration,
        }
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        if let Some(p) = &self.progress {
            p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

struct StreamPicker {
    slot: usize,
    path: PathBuf,
    id: FileId,
    streams: Vec<AudioStream>,
    choice: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SearchStep {
    View,
    Millisecond,
    Sample,
}

/// An action that waits for a click in the comparison (action mode "where you click", see `ActionAt`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Pick {
    /// C: cut the second track.
    Cut,
    /// S, Shift+S, Ctrl+S: search the delay.
    Search(SearchStep),
    /// T: match the pitch.
    MatchPitch,
    /// Match to second track (the button in the Original popup): match the original's level over the range between
    /// two clicks. `start` is the timeline time of the first click (None: waiting for it).
    MatchFx { start: Option<f64> },
}

impl Pick {
    /// The icon of the action, shown in the label that follows the mouse.
    fn icon(self) -> &'static str {
        match self {
            Pick::Cut => icons::SCISSORS,
            Pick::Search(_) => icons::SEARCH,
            Pick::MatchPitch => icons::MUSIC,
            Pick::MatchFx { .. } => icons::GAUGE,
        }
    }

    /// The hint shown while the action waits for a click.
    fn hint(self) -> &'static str {
        match self {
            Pick::Cut => tr("Click where to cut (Esc cancels)"),
            Pick::Search(_) => tr("Click where to search (wheel: range, Esc cancels)"),
            Pick::MatchPitch => tr("Click where to match the pitch (wheel: range, Esc cancels)"),
            Pick::MatchFx { start: None } => tr("Click where the range to match starts (Esc cancels)"),
            Pick::MatchFx { start: Some(_) } => tr("Click where the range to match ends (Esc cancels)"),
        }
    }

    /// Whether the action compares a range of columns (its size follows the wheel while the action waits).
    fn uses_window(self) -> bool {
        !matches!(self, Pick::Cut | Pick::MatchFx { .. })
    }
}

/// What pressing the key of an action does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum KeyAction {
    /// Wait for a click.
    Arm(Pick),
    /// The same key again: stop waiting.
    Cancel,
    /// Act at once at the position line.
    Now(Pick),
}

/// What the key of `key` does in action mode `at` while `armed` waits for a click.
fn key_action(at: crate::config::ActionAt, armed: Option<Pick>, key: Pick) -> KeyAction {
    match at {
        crate::config::ActionAt::Mouse | crate::config::ActionAt::Position => KeyAction::Now(key),
        crate::config::ActionAt::Click if armed == Some(key) => KeyAction::Cancel,
        crate::config::ActionAt::Click => KeyAction::Arm(key),
    }
}

#[derive(PartialEq)]
struct RenderKey {
    cols: usize,
    spec_rows: usize,
    env_rows: usize,
    wave_rows: usize,
    view: View,
    ids: [Option<u64>; 2],
}

#[cfg(debug_assertions)]
struct DebugState {
    started: Instant,
    shot_path: Option<PathBuf>,
    requested: bool,
    /// Open the Original popup (HDSYNC_DEBUG_OPEN=original or original_match).
    open_original: bool,
    /// Run "Match to second track" once the tracks are decoded (HDSYNC_DEBUG_OPEN=original_match).
    run_match: bool,
    /// Open the popup of the first gap once there is one (HDSYNC_DEBUG_OPEN=gap).
    open_gap: bool,
    /// HDSYNC_DEBUG_POS: the position line once the first track is loaded.
    pos: Option<f64>,
    /// HDSYNC_DEBUG_HIDE: which tracks the picture shows after a track was opened.
    hide: Option<[bool; 2]>,
}

pub struct PitchApp {
    /// Physical keys that type `[` (true) or `]` (false) together with
    /// AltGr/Option on the user's layout (e.g. F and G on Hungarian). Learned
    /// from key events; Shift+AltGr+key does not type a bracket, so it is
    /// matched by the physical key.
    bracket_keys: Vec<(Key, bool)>,
    #[cfg(debug_assertions)]
    debug: DebugState,
    ctx: egui::Context,
    cfg: Config,
    saved_cfg: Config,
    last_save: Instant,
    tools: Option<Tools>,
    tracks: [Option<Track>; 2],
    pos: f64,
    toolbar_widths: [f32; 4],
    controls_widths: [f32; 3],
    /// The pane whose label is being dragged to reorder the panes.
    pane_drag: Option<canvas::PaneDrag>,
    offset: f64,
    ratio: f64,
    cache: Arc<ColumnCache>,
    renderer: Renderer,
    texture: Option<TextureHandle>,
    /// The view and column count the texture was rendered for.
    shown_view: Option<(View, usize)>,
    generation: u64,
    shown_generation: u64,
    last_key: Option<RenderKey>,
    last_versions: [u64; 3],
    last_complete: bool,
    last_submit: Instant,
    searching: Option<Receiver<Result<search::SearchResult, String>>>,
    /// "Match pitch" running (see `start_pitch_match`).
    pitch_matching: Option<Receiver<Result<pitch::Found, String>>>,
    /// "Match to second track" running (see `start_match_range`).
    matching: Option<MatchJob>,
    message: Option<(String, bool, Instant)>,
    picker: Option<StreamPicker>,
    /// How the original is brought to the second track's channels (per project; None: not chosen yet).
    fill_downmix: Option<FillDownmix>,
    /// The export window and the settings it edits (stored in the config when Export is pressed).
    show_export: bool,
    /// The result of the last frame-based export, shown in a window until it is closed.
    frame_report: Option<crate::frame_export::Report>,
    export_settings: export::Settings,
    show_shortcuts: bool,
    show_about: bool,
    /// Custom colours window; only shown while the Custom scheme is selected.
    show_custom_colors: bool,
    /// Hue, saturation and value (0..1) of the three custom colours, kept so hue survives value 0 or saturation 0.
    custom_hsv: [[f32; 3]; 3],
    /// Last measured size of the cache folder, when it was started, and the pending background measurement.
    cache_size: Option<u64>,
    cache_size_at: Option<Instant>,
    cache_size_rx: Option<Receiver<u64>>,
    show_changelog: bool,
    changelog: ChangelogState,
    /// The Tools setup window and its state (kept while hidden so a download goes on).
    show_tools: bool,
    tools_window: Option<tools_window::ToolsWindow>,
    /// The message bar offers to download the tools (the message is about a missing tool).
    message_download: bool,
    show_update: bool,
    update: UpdateState,
    logo: Option<TextureHandle>,
    /// The flags of View > Language in the order of `Lang::ALL`, loaded when the submenu is first opened.
    flags: Option<Vec<TextureHandle>>,
    applied_theme: Option<Theme>,
    applied_scale: u32,
    applied_font: FontChoice,
    applied_language: Lang,
    zoom_accum: f32,
    /// Fractional wheel notches / pinch left over for the frequency zoom beside the picture.
    freq_zoom_accum: f32,
    last_area: Option<(Rect, usize)>,
    /// Which tracks the picture shows (the user hides one with the eye on its label, H or the View menu); not saved.
    shown: [bool; 2],
    /// The segments of the second track. `offset` is the editable offset of segment `active`.
    edit: Edit,
    /// Undo and redo of `edit` (see `record`).
    history: History<Edit>,
    /// The segment at the position line (see `sync_edit`).
    active: usize,
    /// The position `active` was computed for.
    active_pos: f64,
    /// Timeline time under the mouse pointer while it is over the comparison area.
    hover_t: Option<f64>,
    /// Centre (timeline seconds), length (seconds) and start of the fading highlight that shows the range a search or pitch match uses.
    search_flash: Option<(f64, f64, std::time::Instant, Pick)>,
    /// Wheel notches not yet applied to the search window while an action waits for a click.
    window_accum: f32,
    /// The segment the running search was started for.
    search_segment: usize,
    /// The second track's frames (read in the background whenever a second track is opened) and the id of the source
    /// they belong to; see `poll_frame_grid`.
    frame_grid: FrameGridState,
    frame_grid_id: Option<u64>,
    /// The original's frames (read the same way whenever the original changes) and the id of its source.
    orig_frame_grid: FrameGridState,
    orig_frame_grid_id: Option<u64>,
    /// Copying the fills from the original's frames was in effect at the last check (it makes the original's gain and
    /// compressor neutral when it becomes so).
    fill_copy_was_active: bool,
    /// Frame mode was active at the last check (it snaps the edit when it becomes active).
    frames_were_active: bool,
    /// Shift+drag in frame mode: the segment's offset when the drag started and how far the mouse moved it since
    /// (the offset itself only takes whole frames).
    drag_base: f64,
    drag_raw: f64,
    /// Which frames are copies and which are re-encoded (drawn when zoomed in), with what it was made for.
    frame_plan: Option<canvas::FramePlan>,
    /// The action that waits for a click in the comparison (the next click does it there).
    pick: Option<Pick>,
    /// The gap settings popup: the cut it is for and where it opens.
    gap_popup: Option<(usize, egui::Pos2)>,
    /// The last cut made (its position in `u`), where Backspace jumps to.
    last_cut: Option<f64>,
    /// Where Backspace jumps back to after it jumped to the last cut.
    jump_back: Option<f64>,
    exporting: Option<export::Running>,
    /// Audio output, opened the first time something is played.
    player: Option<playback::Player>,
    /// The output while it is being opened, and the play that waits for it.
    sound: playback::SoundWait,
    /// Master mute (not saved); the player's gain is 0 while set, `cfg.play_volume_db` is kept.
    muted: bool,
    /// Playback being prepared: the frames and the position they start at.
    play_rx: Option<Receiver<(Vec<[f32; 2]>, f64)>>,
    /// Position on the original where the current playback started.
    play_start: f64,
    /// Playback that runs until it is stopped (see `continuous.rs`).
    cont: Option<continuous::Cont>,
    /// Time range being played or prepared, highlighted on the canvas.
    play_range: Option<(f64, f64)>,
    /// Files and projects being opened in the background (see `opening.rs`).
    opening: Opening,
    /// The video preview window (see `video_window.rs`).
    vid: VideoUi,
    /// The video preview in mpv (see `mpv_bridge.rs`).
    mpv: mpv_bridge::MpvUi,
    /// The project file that was opened or written with the project dialog.
    project_path: Option<PathBuf>,
    /// What counts as saved (see `dirty`).
    saved: Option<saved::Saved>,
    /// The question on the screen (see `pending.rs`).
    pending: Option<pending::Pending>,
    /// The unsaved changes of the batch of files being opened were already asked about.
    replace_ok: bool,
    /// The close that was asked about may happen.
    allow_close: bool,
    /// The updated program, started when the window really closes.
    relaunch: Option<PathBuf>,
}

/// A running "Match to second track": the result, how to stop it and the sources it measures.
struct MatchJob {
    rx: Receiver<Result<match_fx::Matched, String>>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Ids of the original's and the second track's source; the result is dropped when either changed.
    ids: [u64; 2],
}

enum ChangelogState {
    Idle,
    Loading(Receiver<(Result<String, String>, Option<LatestRelease>)>),
    /// `text` is the changelog from main (or its error); `latest` the latest GitHub release, if it could be read.
    Loaded { text: Result<String, String>, latest: Option<LatestRelease> },
    Failed(String),
}

enum UpdateState {
    Idle,
    Running {
        progress: update::Progress,
        version: String,
        rx: Receiver<Result<PathBuf, String>>,
    },
    Failed(String),
}




/// Why the original's gain and compressor cannot be changed while the fills are copied from its frames.
pub(super) const FILL_COPY_FX_NOTE: &str = tr_mark!("Not used while fills are copied from the original's frames (Copy fills)");

/// Whether opening a track the user chose resets the original's gain and compressor: when it is another file or
/// audio stream than the one in the slot (or there was none).
fn opening_resets_fx(old: Option<(&std::path::Path, usize)>, new_path: &std::path::Path, new_audio_index: usize) -> bool {
    old != Some((new_path, new_audio_index))
}

/// Puts the original's gain and compressor and the second track's pitch back to the defaults as one undo step
/// (`before` is the edit to come back to); nothing is recorded when they already are the defaults. Returns whether
/// it changed.
fn reset_fx_and_pitch(edit: &mut Edit, before: &Edit, history: &mut History<Edit>) -> bool {
    let fx_set = edit.original_fx != OriginalFx::default();
    if !fx_set && edit.pitch_cents == 0.0 {
        return false;
    }
    history.record_new(if fx_set { EditKind::OriginalFx } else { EditKind::Pitch }, before);
    edit.original_fx = OriginalFx::default();
    edit.pitch_cents = 0.0;
    true
}

impl PitchApp {
    pub fn new(cc: &eframe::CreationContext<'_>, files: Vec<PathBuf>) -> Self {
        crate::console::set_context(&cc.egui_ctx);
        #[cfg(target_os = "macos")]
        crate::macos_open::set_context(&cc.egui_ctx);
        let (cfg, broken_config) = Config::load_checked();
        i18n::set(cfg.language);
        let font_problem = icons::install_fonts(&cc.egui_ctx, cfg.font, cfg.language);
        cc.egui_ctx.set_zoom_factor(cfg.ui_scale as f32 / 100.0);
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let tools = ffmpeg::locate(cfg.tools_mode, &cfg.ffmpeg_path, &cfg.sox_path);
        let cache = Arc::new(ColumnCache::default());
        cache.envelopes.set_context(&cc.egui_ctx);
        let logo = image::load_from_memory(include_bytes!("../../assets/icon-256.png")).ok().map(|img| {
            let img = img.to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            cc.egui_ctx.load_texture(
                "logo",
                egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()),
                TextureOptions::LINEAR,
            )
        });
        let (cfg_scale, cfg_font, cfg_language) = (cfg.ui_scale, cfg.font, cfg.language);
        let mut app = Self {
            bracket_keys: vec![(Key::F, true), (Key::G, false)],
            #[cfg(debug_assertions)]
            debug: DebugState {
                started: Instant::now(),
                shot_path: std::env::var_os("HDSYNC_DEBUG_SCREENSHOT").map(PathBuf::from),
                requested: false,
                open_gap: false,
                open_original: false,
                run_match: false,
                pos: std::env::var("HDSYNC_DEBUG_POS").ok().and_then(|v| v.parse::<f64>().ok()),
                hide: match std::env::var("HDSYNC_DEBUG_HIDE").as_deref() {
                    Ok("original") => Some([false, true]),
                    Ok("second") => Some([true, false]),
                    _ => None,
                },
            },
            ctx: cc.egui_ctx.clone(),
            saved_cfg: cfg.clone(),
            ratio: 1.0,
            cfg,
            last_save: Instant::now(),
            tools,
            tracks: [None, None],
            pos: 0.0,
            toolbar_widths: [0.0; 4],
            controls_widths: [0.0; 3],
            pane_drag: None,
            offset: 0.0,
            renderer: Renderer::new(&cc.egui_ctx, cache.clone()),
            cache,
            texture: None,
            shown_view: None,
            generation: 0,
            shown_generation: 0,
            last_key: None,
            last_versions: [0, 0, 0],
            last_complete: true,
            last_submit: Instant::now(),
            searching: None,
            pitch_matching: None,
            matching: None,
            message: None,
            picker: None,
            fill_downmix: None,
            show_export: false,
            frame_report: None,
            export_settings: export::Settings::default(),
            show_shortcuts: false,
            show_about: false,
            show_custom_colors: false,
            custom_hsv: [[0.0; 3]; 3],
            edit: Edit::new(0.0),
            history: History::default(),
            active: 0,
            active_pos: 0.0,
            hover_t: None,
            search_flash: None,
            window_accum: 0.0,
            search_segment: 0,
            frame_grid: FrameGridState::None,
            frame_grid_id: None,
            orig_frame_grid: FrameGridState::None,
            orig_frame_grid_id: None,
            fill_copy_was_active: false,
            frames_were_active: false,
            drag_base: 0.0,
            drag_raw: 0.0,
            frame_plan: None,
            pick: None,
            gap_popup: None,
            last_cut: None,
            jump_back: None,
            exporting: None,
            player: None,
            sound: playback::SoundWait::default(),
            muted: false,
            play_rx: None,
            play_start: 0.0,
            cont: None,
            play_range: None,
            opening: Opening::default(),
            cache_size: None,
            cache_size_at: None,
            cache_size_rx: None,
            show_changelog: false,
            changelog: ChangelogState::Idle,
            show_tools: false,
            tools_window: None,
            message_download: false,
            show_update: false,
            update: UpdateState::Idle,
            logo,
            flags: None,
            applied_theme: None,
            applied_scale: cfg_scale,
            applied_font: cfg_font,
            applied_language: cfg_language,
            zoom_accum: 0.0,
            freq_zoom_accum: 0.0,
            last_area: None,
            shown: [true, true],
            vid: VideoUi::new(),
            mpv: mpv_bridge::MpvUi::default(),
            project_path: None,
            saved: None,
            pending: None,
            replace_ok: false,
            allow_close: false,
            relaunch: None,
        };
        if let Some(problem) = font_problem {
            app.error(problem);
        }
        if let Some(broken) = broken_config {
            let error = broken.error;
            app.error(if broken.kept {
                trf!("config.toml could not be read ({error}): the defaults are used and the file was copied to config.toml.bak", error)
            } else {
                trf!("config.toml could not be read ({error}): the defaults are used", error)
            });
        }
        app.update_ratio();
        update::cleanup_leftovers();
        app.start_changelog_fetch();
        #[cfg(debug_assertions)]
        {
            if let Ok(files) = std::env::var("HDSYNC_DEBUG_FILES") {
                for (slot, path) in files.split(';').filter(|p| !p.is_empty()).take(2).enumerate() {
                    app.open_path(slot, PathBuf::from(path));
                }
            }
            match std::env::var("HDSYNC_DEBUG_OPEN").as_deref() {
                Ok("tools") => app.open_tools_window(&cc.egui_ctx),
                Ok("about") => app.show_about = true,
                Ok("shortcuts") => app.show_shortcuts = true,
                Ok("gap") => app.debug.open_gap = true,
                Ok("original") => app.debug.open_original = true,
                Ok("original_match") => (app.debug.open_original, app.debug.run_match) = (true, true),
                _ => {}
            }
            app.debug_video_init();
            // Kept by the first track that loads (opening is in the background and resets the position).
            if let Some(pos) = app.debug.pos {
                app.pos = pos;
            }
        }
        if app.tools_missing() {
            crate::console::log("Tools were not found");
        }
        // Command line files: a single project file opens the project instead of the two tracks (found out
        // in the background, like all opening).
        app.open_files(files, true);
        app
    }

    /// Whether the set of tools is not complete (nothing found, or sox is missing).
    fn tools_missing(&self) -> bool {
        self.tools.as_ref().is_none_or(|t| !t.complete())
    }

    /// Debug builds only: save a screenshot once everything is drawn, then quit.
    #[cfg(debug_assertions)]
    fn debug_screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.debug.shot_path.clone() else { return };
        if self.debug.requested || self.debug_video_active() {
            return;
        }
        let loaded = !self.opening_busy() && self.tracks.iter().flatten().all(|t| t.progress.as_ref().is_none_or(|p| p.is_finished()));
        let any = self.tracks.iter().any(Option::is_some);
        let drawn = !any || (self.shown_generation == self.generation && self.generation > 0 && self.last_complete);
        let tools_ready = !self.show_tools
            || self.debug.started.elapsed() > Duration::from_secs(20)
            || self.tools_window.as_ref().is_none_or(|w| w.check_finished());
        if self.debug.run_match && loaded && drawn && self.match_blocker().is_none() {
            self.debug.run_match = false;
            self.start_match_range((f64::NEG_INFINITY, f64::INFINITY));
        }
        if self.debug.started.elapsed() < Duration::from_millis(1500) || !loaded || !drawn || !tools_ready || self.debug.run_match || self.matching.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        self.debug.requested = true;
        let repaint = ctx.clone();
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
            let rgba = img.as_raw().to_vec();
            if let Some(out) = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, rgba) {
                if let Err(e) = out.save(&path) {
                    eprintln!("screenshot failed: {e}");
                }
            }
            repaint.send_viewport_cmd(egui::ViewportCommand::Close);
            repaint.request_repaint();
        })));
        ctx.request_repaint();
    }

    fn info(&mut self, text: impl Into<String>) {
        let text = text.into();
        crate::console::log(&text);
        self.message = Some((text, false, Instant::now()));
        self.message_download = false;
    }

    fn error(&mut self, text: impl Into<String>) {
        let text = text.into();
        crate::console::log(format!("error: {text}"));
        self.message = Some((text, true, Instant::now()));
        self.message_download = false;
    }

    /// An error about a missing tool: the message bar gets a "Tools setup" button.
    fn error_download(&mut self, text: impl Into<String>) {
        self.error(text);
        self.message_download = true;
    }

    fn update_ratio(&mut self) {
        if let (Some(i), Some(o)) = (fps::parse(&self.cfg.input_fps), fps::parse(&self.cfg.output_fps)) {
            self.ratio = o / i;
        }
    }

    fn step(&self) -> f64 {
        step_seconds(self.cfg.zoom)
    }

    /// The timeline's end: the later of the original's end and the second track's end as heard (its delay, the
    /// stretch mode and ratio, a deleted tail).
    fn timeline_len(&self) -> Option<f64> {
        let orig = self.tracks[0].as_ref().and_then(Track::duration);
        let second = self.tracks[1]
            .as_ref()
            .and_then(Track::duration)
            .map(|len| canvas::track_bounds(&self.edit, self.cfg.stretch_mode, self.ratio, len).1);
        timeline_end(orig, second)
    }

    /// The custom scheme's colours: original, overlap, second track.
    fn custom_colors(&self) -> [egui::Color32; 3] {
        [self.cfg.custom_original, self.cfg.custom_overlap, self.cfg.custom_second].map(|c| egui::Color32::from_rgb(c.0[0], c.0[1], c.0[2]))
    }

    /// [original, overlap, second] colours of `scheme` for labels and menu samples.
    fn sample_colors(&self, scheme: ColorScheme, light: bool) -> [egui::Color32; 3] {
        scheme.sample_colors(light, self.custom_colors())
    }

    /// The FFT window in ms at the current zoom (see `spectrum::effective_window_ms`).
    fn effective_window_ms(&self) -> f32 {
        spectrum::effective_window_ms(self.cfg.fft_window_ms, self.step(), self.cfg.fft_window_follows_zoom)
    }

    fn view(&self) -> View {
        let (u_lo, u_hi) = freq_window(self.cfg.freq_zoom, self.cfg.freq_scroll);
        View {
            pos: self.pos,
            edit: self.edit.clone(),
            step: self.step(),
            mode: self.cfg.stretch_mode,
            ratio: self.ratio,
            fmax: self.cfg.max_frequency as f64,
            log_freq: self.cfg.log_frequency,
            window_ms: self.effective_window_ms(),
            brightness: self.cfg.brightness,
            envelope: self.cfg.envelope,
            scheme: self.cfg.color_scheme,
            custom: self.custom_colors(),
            light: !self.ctx.global_style().visuals.dark_mode,
            low_at_top: self.cfg.low_frequencies_at_top,
            meter_down: self.cfg.meter_grows_down,
            meter_linear: self.cfg.meter_linear,
            pane_order: self.cfg.pane_order_indices(),
            u_lo,
            u_hi,
            shown: shown::visible(self.shown, self.loaded()),
        }
    }

    /// Which tracks are loaded and not waiting for the downmix choice (the ones the picture can draw).
    fn loaded(&self) -> [bool; 2] {
        self.sources().map(|s| s.is_some())
    }

    /// Whether the picture draws `track` (see `shown::visible`).
    fn is_shown(&self, track: usize) -> bool {
        shown::visible(self.shown, self.loaded())[track]
    }

    /// Hiding `track` is allowed: both tracks are loaded and drawn.
    fn can_hide(&self, track: usize) -> bool {
        shown::can_hide(self.shown, self.loaded(), track)
    }

    /// Hides or shows `track` in the picture; the last drawn track stays.
    fn toggle_shown(&mut self, track: usize) {
        let loaded = self.loaded();
        shown::toggle(&mut self.shown, loaded, track);
    }

    fn sources(&self) -> render::Tracks {
        [
            self.tracks[0].as_ref().filter(|t| !t.awaiting_downmix).map(|t| t.source.clone()),
            self.tracks[1].as_ref().map(|t| t.source.clone()),
        ]
    }

    fn clamp_pos(&mut self) {
        let max = self.timeline_len().unwrap_or(f64::MAX);
        self.pos = self.pos.clamp(0.0, max.max(0.0));
    }

    // ---------------------------------------------------------------- files

    fn open_dialog(&mut self, slot: usize) {
        let title = if slot == 0 { tr("Open original track") } else { tr("Open second track") };
        let mut dialog = rfd::FileDialog::new()
            .set_title(title)
            .add_filter(tr("Audio and video"), MEDIA_EXTENSIONS)
            .add_filter(tr("All files"), &["*"]);
        if !self.cfg.last_dir.is_empty() && Path::new(&self.cfg.last_dir).is_dir() {
            dialog = dialog.set_directory(&self.cfg.last_dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_path(slot, path);
        }
    }

    fn make_source(&self, path: &Path, id: &FileId, stream: &AudioStream, matched: Option<source::MatchTo>, ctx: &egui::Context) -> Option<Track> {
        let tools = self.tools.as_ref()?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let src: Arc<PcmSource> = source::start_upfront_id(tools, path, id, stream, matched.clone(), ctx);
        Some(Track {
            path: path.to_path_buf(),
            id: id.clone(),
            name,
            stream: stream.clone(),
            progress: Some(src.progress.clone()),
            source: src,
            matched,
            awaiting_downmix: false,
        })
    }

    /// A loaded original that is not decoded until the downmix choice is made.
    fn make_placeholder(path: &Path, id: &FileId, stream: &AudioStream) -> Track {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Track {
            path: path.to_path_buf(),
            id: id.clone(),
            name,
            stream: stream.clone(),
            source: PcmSource::placeholder(stream),
            progress: None,
            matched: None,
            awaiting_downmix: true,
        }
    }

    /// The original waits for the downmix choice (nothing of it is decoded, drawn, played or searched).
    fn original_waiting(&self) -> bool {
        self.tracks[0].as_ref().is_some_and(|t| t.awaiting_downmix)
    }

    /// The user opens a track: the downmix choice of the project is forgotten.
    fn load_track(&mut self, slot: usize, path: PathBuf, id: FileId, stream: AudioStream) {
        self.fill_downmix = None;
        self.load_track_keep_choice(slot, path, id, stream, true);
    }

    /// The matched decode of the original applies and the choice can be made (more channels, a Dolby matrix exists).
    pub(super) fn downmix_choice_applies(&self) -> bool {
        match (self.tracks[0].as_ref(), self.tracks[1].as_ref()) {
            (Some(a), Some(b)) => {
                a.stream.channels > b.stream.channels
                    && b.stream.channels > 0
                    && export::dolby_pan(&a.stream.layout, b.stream.channels as usize).is_some()
            }
            _ => false,
        }
    }

    /// The prompt for the downmix choice is due.
    pub(super) fn downmix_prompt_needed(&self) -> bool {
        self.fill_downmix.is_none()
            && self.downmix_choice_applies()
            && self.tracks[0].is_some()
            && self.tracks[1].is_some()
    }

    pub(super) fn set_fill_downmix(&mut self, choice: FillDownmix) {
        self.fill_downmix = Some(choice);
        self.refresh_sources();
    }

    /// Re-creates a track's source (keeping its volume) when what it should be decoded to changed:
    /// the original is matched to the second track's channels, the second track is always a direct mixdown.
    fn refresh_sources(&mut self) {
        for slot in [1, 0] {
            let Some(track) = self.tracks[slot].as_ref() else { continue };
            let (want, awaiting) = if slot == 0 {
                plan_original(&track.stream, self.tracks[1].as_ref().map(|t| &t.stream), self.fill_downmix).decode()
            } else {
                (None, false)
            };
            if track.matched == want && track.awaiting_downmix == awaiting {
                continue;
            }
            let (path, id, stream) = (track.path.clone(), track.id.clone(), track.stream.clone());
            let new = if awaiting {
                // Dropping the old track cancels its decode.
                Self::make_placeholder(&path, &id, &stream)
            } else {
                let ctx = self.ctx_handle();
                let Some(new) = self.make_source(&path, &id, &stream, want, &ctx) else { continue };
                new
            };
            if let Some(old) = self.tracks[slot].replace(new) {
                self.cache.forget_source(old.source.id());
            }
        }
    }

    /// `user`: the user opened the track (not a project): another file or audio stream resets the original's gain
    /// and compressor.
    fn load_track_keep_choice(&mut self, slot: usize, path: PathBuf, id: FileId, stream: AudioStream, user: bool) {
        let ctx = self.ctx_handle();
        let (matched, awaiting) = if slot == 0 {
            plan_original(&stream, self.tracks[1].as_ref().map(|t| &t.stream), self.fill_downmix).decode()
        } else {
            (None, false)
        };
        if let (0, Some(m), Some(dub)) = (slot, &matched, self.tracks[1].as_ref()) {
            if m.downmix == FillDownmix::Ffmpeg && stream.channels > dub.stream.channels && self.fill_downmix.is_none() {
                crate::console::log(format!(
                    "no Dolby downmix from {} to {} channels, using ffmpeg's conversion for the original",
                    if stream.layout.is_empty() { "an unknown layout" } else { &stream.layout },
                    dub.stream.channels
                ));
            }
        }
        let track = if awaiting {
            Self::make_placeholder(&path, &id, &stream)
        } else {
            let Some(track) = self.make_source(&path, &id, &stream, matched, &ctx) else { return };
            track
        };
        let other = opening_resets_fx(self.tracks[slot].as_ref().map(|t| (t.path.as_path(), t.stream.audio_index)), &path, stream.audio_index);
        let reset_fx = user && other;
        if slot == 0 && other {
            // The external video belongs to the original (a project sets its own after the tracks).
            self.video_close_external();
        }
        if let Some(old) = self.tracks[slot].take() {
            self.cache.forget_source(old.source.id());
        }
        if reset_fx && slot == 0 {
            let before = self.edit_snapshot();
            reset_fx_and_pitch(&mut self.edit, &before, &mut self.history);
        }
        self.shown[slot] = true;
        #[cfg(debug_assertions)]
        if let Some(hide) = self.debug.hide {
            self.shown = hide;
        }
        if slot == 1 {
            self.offset = 0.0;
            self.clear_cuts();
            self.history.clear();
            if reset_fx {
                self.edit.original_fx = OriginalFx::default();
                self.edit.pitch_cents = 0.0;
            }
        }
        if self.tracks.iter().all(Option::is_none) {
            self.pos = 0.0;
            #[cfg(debug_assertions)]
            if let Some(p) = self.debug.pos {
                self.pos = p;
            }
        }
        self.info(trf!("Opened {file} ({details})", file = track.name, details = track.stream.describe()));
        self.tracks[slot] = Some(track);
        self.video_probe(slot);
        if slot == 1 {
            self.refresh_sources();
            self.project_path = None;
            self.set_baseline(false);
        }
    }

    fn ctx_handle(&self) -> egui::Context {
        self.ctx.clone()
    }

    /// Restores every setting except the language, ffmpeg path, last folder and window size.
    fn reset_to_defaults(&mut self) {
        let d = Config::default();
        let keep = (
            std::mem::take(&mut self.cfg.ffmpeg_path),
            std::mem::take(&mut self.cfg.last_dir),
            self.cfg.window_width,
            self.cfg.window_height,
            self.cfg.language,
        );
        self.cfg = Config {
            ffmpeg_path: keep.0,
            last_dir: keep.1,
            window_width: keep.2,
            window_height: keep.3,
            language: keep.4,
            ..d
        };
        self.shown = [true, true];
        self.video_close_external();
        let before = self.edit_snapshot();
        reset_fx_and_pitch(&mut self.edit, &before, &mut self.history);
        // Its result would put the old pitch back.
        self.pitch_matching = None;
        if let Some(job) = self.matching.take() {
            // Its result would put the old settings back.
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.update_ratio();
        self.info(tr("Settings reset to defaults"));
    }

    fn close_all(&mut self) {
        self.opening_clear();
        self.video_stop();
        for slot in 0..2 {
            self.video_forget(slot);
        }
        self.video_close_external();
        for t in self.tracks.iter_mut() {
            if let Some(old) = t.take() {
                self.cache.forget_source(old.source.id());
            }
        }
        self.fill_downmix = None;
        self.shown = [true, true];
        self.texture = None;
        self.shown_view = None;
        self.last_key = None;
        self.pos = 0.0;
        self.offset = 0.0;
        self.clear_cuts();
        self.edit.original_fx = OriginalFx::default();
        self.edit.pitch_cents = 0.0;
        self.pitch_matching = None;
        self.history.clear();
        self.project_path = None;
        self.set_baseline(false);
    }

    fn swap_tracks(&mut self) {
        self.tracks.swap(0, 1);
        self.video_swap();
        self.fill_downmix = None;
        self.refresh_sources();
        self.offset = 0.0;
        self.clear_cuts();
        self.history.clear();
        self.project_path = None;
        self.set_baseline(false);
    }

    /// Measure the cache folder on a background thread unless a measurement is running or (when not `force`)
    /// the last one is younger than 2 seconds. Takes up a finished result.
    fn refresh_cache_size(&mut self, ctx: &egui::Context, force: bool) {
        if let Some(rx) = &self.cache_size_rx {
            match rx.try_recv() {
                Ok(n) => {
                    self.cache_size = Some(n);
                    self.cache_size_rx = None;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => self.cache_size_rx = None,
                Err(crossbeam_channel::TryRecvError::Empty) => return,
            }
        }
        if !force && self.cache_size_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.cache_size_rx = Some(rx);
        self.cache_size_at = Some(Instant::now());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(source::dir_size(&source::cache_dir()));
            ctx.request_repaint();
        });
    }

    fn clear_cache(&mut self) {
        let dir = source::cache_dir();
        let mut removed = 0u64;
        let mut freed = 0u64;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                let in_use = self.tracks.iter().flatten().any(|t| {
                    t.progress.as_ref().is_some_and(|p| !p.is_finished()) && p.extension().is_some_and(|x| x == "partial")
                });
                if in_use {
                    continue;
                }
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(&p).is_ok() {
                    removed += 1;
                    freed += size;
                }
            }
        }
        self.info(trf!("Removed {count} cached files ({size} MB)", count = removed, size = format!("{:.1}", freed as f64 / 1e6)));
    }

    // ---------------------------------------------------------------- cutting

    /// Back to one segment with the current offset.
    fn clear_cuts(&mut self) {
        self.edit = Edit { original_fx: self.edit.original_fx, pitch_cents: self.edit.pitch_cents, ..Edit::new(self.offset) };
        self.active = 0;
        self.active_pos = self.pos;
        self.pick = None;
        self.gap_popup = None;
        self.last_cut = None;
        self.jump_back = None;
    }

    /// Keeps `offset` (what the movement code edits) and the active segment in step: a changed `offset` is
    /// written to the active segment; when the position line moved, the active segment is the one there and
    /// its offset is loaded. Moving the second track never switches the segment.
    fn sync_edit(&mut self) {
        if self.active >= self.edit.len() {
            self.active = self.edit.len() - 1;
        }
        if let Some(grid) = self.frames() {
            // Whatever moved the offset, it stays on the frames.
            if !grid.aligned_offset(self.offset) {
                self.offset = grid.snap_offset(self.offset);
            }
        }
        if self.edit.offsets[self.active] != self.offset {
            self.edit.offsets[self.active] = self.offset;
        }
        if self.pos != self.active_pos {
            self.recompute_active();
        }
    }

    // ---------------------------------------------------------------- undo

    /// The edit as it is now, with the active segment's pending offset applied (see `sync_edit`).
    fn edit_snapshot(&self) -> Edit {
        let mut e = self.edit.clone();
        if let Some(o) = e.offsets.get_mut(self.active) {
            *o = self.offset;
        }
        e
    }

    /// Call before changing the edit by hand. Changes of the same kind less than a second apart are one step.
    pub(super) fn record(&mut self, kind: EditKind) {
        let before = self.edit_snapshot();
        self.history.record(kind, Instant::now(), &before, false);
    }

    /// Like `record`, for a drag: all changes up to `end_gesture` are one step, however long it takes.
    pub(super) fn record_held(&mut self, kind: EditKind) {
        let before = self.edit_snapshot();
        self.history.record(kind, Instant::now(), &before, true);
    }

    /// Call before a change that is a step of its own.
    pub(super) fn record_new(&mut self, kind: EditKind) {
        let before = self.edit_snapshot();
        self.history.record_new(kind, &before);
    }

    /// The end of a drag: the next change is a new step.
    pub(super) fn end_gesture(&mut self) {
        self.history.break_group();
    }

    pub(super) fn undo(&mut self) {
        let current = self.edit_snapshot();
        match self.history.undo(&current) {
            Some((edit, kind)) => {
                self.restore_edit(edit, kind);
                self.info(trf!("Undo: {step}", step = kind.label()));
            }
            None => self.info(tr("Nothing to undo")),
        }
    }

    pub(super) fn redo(&mut self) {
        let current = self.edit_snapshot();
        match self.history.redo(&current) {
            Some((edit, kind)) => {
                self.restore_edit(edit, kind);
                self.info(trf!("Redo: {step}", step = kind.label()));
            }
            None => self.info(tr("Nothing to redo")),
        }
    }

    /// Puts back an edit from the history and brings the derived state in line with it.
    fn restore_edit(&mut self, edit: Edit, kind: EditKind) {
        self.edit = edit;
        self.gap_popup = None;
        self.pick = None;
        if let Some(u) = self.last_cut {
            if !self.edit.cuts.iter().any(|c| (c - u).abs() < 1e-9) {
                self.last_cut = None;
                self.jump_back = None;
            }
        }
        match kind {
            EditKind::Move(k) | EditKind::Reset(k) if k < self.edit.len() => {
                self.active = k;
                self.active_pos = self.pos;
                self.offset = self.edit.offsets[k];
            }
            _ => self.recompute_active(),
        }
    }

    /// Makes segment `k` the editable one and keeps it until the position line moves.
    fn select_segment(&mut self, k: usize) {
        self.sync_edit();
        let k = k.min(self.edit.len() - 1);
        self.active = k;
        self.active_pos = self.pos;
        self.offset = self.edit.offsets[k];
    }

    /// The segment a Shift move affects: the one under the mouse, else the one at the position line.
    fn shift_target(&self) -> usize {
        self.edit.active_at(self.hover_t.unwrap_or(self.pos))
    }

    /// The active segment is the one at the position line; its offset becomes the editable one.
    fn recompute_active(&mut self) {
        self.active = self.edit.active_at(self.pos);
        self.active_pos = self.pos;
        self.offset = self.edit.offsets[self.active];
    }

    /// The key or button of an action (see `Config::action_at`): waits for a click, stops waiting, or acts at once at
    /// the position line.
    fn press_pick(&mut self, key: Pick) {
        match key_action(self.cfg.action_at, self.pick, key) {
            KeyAction::Cancel => self.pick = None,
            KeyAction::Now(pick) => {
                let t = if self.cfg.action_at == crate::config::ActionAt::Mouse { self.hover_t.unwrap_or(self.pos) } else { self.pos };
                self.run_pick(pick, t);
            }
            KeyAction::Arm(pick) => match self.pick_blocker(pick) {
                Some(why) => self.error(why),
                None => {
                    self.pick = Some(pick);
                    // The message bar shows the hint of the waiting action in its place.
                    self.message = None;
                }
            },
        }
    }

    /// Why `pick` cannot be armed now (None: it can).
    fn pick_blocker(&self, pick: Pick) -> Option<&'static str> {
        match pick {
            Pick::Cut => self.tracks[1].is_none().then_some(tr("Open the second track to cut it.")),
            Pick::Search(_) => self.search_blocker(),
            Pick::MatchPitch => self.pitch_blocker(),
            Pick::MatchFx { .. } => self.match_blocker(),
        }
    }

    /// Does `pick` at timeline time `t`.
    fn run_pick(&mut self, pick: Pick, t: f64) {
        if let Some(why) = self.pick_blocker(pick) {
            self.error(why);
            return;
        }
        match pick {
            Pick::Cut => self.cut_at(t),
            Pick::Search(kind) => self.start_search_at(kind, t),
            Pick::MatchPitch => self.start_pitch_match_at(t),
            Pick::MatchFx { start: None } => {
                self.pick = Some(Pick::MatchFx { start: Some(t) });
                self.message = None;
            }
            Pick::MatchFx { start: Some(s) } => {
                self.pick = None;
                self.start_match_between(s.min(t), s.max(t));
            }
        }
    }

    /// A click in the comparison while an action waits: does it at the clicked time `t`. A failed cut stays armed.
    fn click_pick(&mut self, pick: Pick, t: f64) {
        if !matches!(pick, Pick::Cut | Pick::MatchFx { .. }) {
            self.pick = None;
        }
        self.run_pick(pick, t);
    }

    /// The search window in columns (`Config::search_window_columns`, limited to the allowed range).
    fn search_window(&self) -> usize {
        search::clamp_window(self.cfg.search_window_columns)
    }

    /// The wheel over the comparison while an action waits: `notches` (positive: up) resize the search window.
    fn resize_search_window(&mut self, notches: f32) {
        self.window_accum += notches;
        let whole = self.window_accum.trunc();
        self.window_accum -= whole;
        if whole != 0.0 {
            self.cfg.search_window_columns = search::step_window(self.search_window(), whole as i32);
        }
    }

    /// The seconds `pick` compares around its time (None: it compares nothing).
    fn pick_span(&self, pick: Pick) -> Option<f64> {
        let step = match pick {
            Pick::Cut => return None,
            Pick::Search(kind) => self.search_step(kind),
            Pick::MatchPitch => self.step(),
            Pick::MatchFx { .. } => return None,
        };
        Some(search::span_seconds(self.search_window(), step))
    }

    /// Cuts the second track at timeline time `t`.
    /// Where a cut asked for at `t` really lands: on a frame boundary of the second track in frame mode.
    fn cut_time(&self, t: f64) -> f64 {
        match self.frames() {
            Some(grid) => {
                let off = self.edit.offsets[self.edit.active_at(t)];
                grid.snap_u(t + off) - off
            }
            None => t,
        }
    }

    fn cut_at(&mut self, t: f64) {
        self.sync_edit();
        let fill = self.cfg.new_gap_fill();
        let before = self.edit_snapshot();
        // In frame mode the cut is on a frame boundary of the second track.
        let t = self.cut_time(t);
        match self.edit.split(t, 0.010, fill) {
            Ok(j) => {
                self.history.record_new(EditKind::Cut, &before);
                self.cfg.remember_gap(&fill);
                self.pick = None;
                self.gap_popup = None;
                self.last_cut = Some(self.edit.cuts[j]);
                self.recompute_active();
                self.info(trf!("Cut {number} at {time}", number = j + 1, time = canvas::format_time(t, true)));
            }
            Err(e) => self.error(e),
        }
    }

    /// Shift+C: lines the active segment up with the one before it (removes the gap or overlap at its left join).
    fn align_with_previous(&mut self) {
        self.sync_edit();
        if self.active == 0 {
            return;
        }
        self.record_new(EditKind::Align);
        self.offset = self.edit.offsets[self.active - 1];
        self.edit.offsets[self.active] = self.offset;
        self.info(trf!("Segment {number} lined up with the one before: delay {delay} ms", number = self.active + 1, delay = format!("{:+.3}", -self.offset * 1000.0)));
    }

    /// Backspace: jumps to the start of the segment after the last cut made, and back again.
    fn jump_to_cut(&mut self) {
        self.sync_edit();
        if let Some(back) = self.jump_back.take() {
            self.pos = back;
        } else if let Some(u) = self.last_cut {
            if let Some(j) = self.edit.cuts.iter().position(|c| (c - u).abs() < 1e-9) {
                self.jump_back = Some(self.pos);
                self.pos = self.edit.join(j).s;
            }
        }
    }

    /// The cut nearest to the position line, if it is within 5 columns.
    pub(super) fn nearest_cut(&self) -> Option<usize> {
        self.edit
            .joins()
            .iter()
            .map(|j| (j.index, ((j.e + j.s) / 2.0 - self.pos).abs()))
            .filter(|(_, d)| *d <= 5.0 * self.step())
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(j, _)| j)
    }

    /// Ctrl+Delete: removes the cut nearest to the position line, if it is within 5 columns.
    fn delete_cut(&mut self) {
        self.sync_edit();
        match self.nearest_cut() {
            Some(j) => {
                let u = self.edit.cuts[j];
                let t = self.edit.join(j).e;
                self.record_new(EditKind::Delete);
                self.edit.remove_cut(j);
                self.gap_popup = None;
                if self.last_cut.is_some_and(|l| (l - u).abs() < 1e-9) {
                    self.last_cut = None;
                    self.jump_back = None;
                }
                self.recompute_active();
                self.info(trf!("Removed the cut at {time}", time = canvas::format_time(t, true)));
            }
            None => self.error(tr("No cut at the position line.")),
        }
    }

    /// The segment Del deletes at timeline time `t` in `edit`: the one there, in an overlap the one `shift_target`
    /// gives. Nothing in a gap or before the head / after the tail.
    fn delete_target(edit: &Edit, t: f64) -> Result<usize, &'static str> {
        if edit.len() < 2 {
            return Err(tr("The only segment cannot be deleted."));
        }
        match edit.locate(t) {
            _ if edit.outside(t) => Err(tr("No segment here to delete.")),
            Place::Inside(k) => Ok(k),
            Place::Overlap { after, .. } => Ok(after),
            Place::Gap { .. } => Err(tr("No segment here to delete.")),
        }
    }

    /// Where a segment deletion looks: the mouse position, else the position line (menus: always the line).
    fn delete_time(&self, mouse: bool) -> f64 {
        if mouse { self.hover_t.unwrap_or(self.pos) } else { self.pos }
    }

    /// Whether a segment can be deleted now (for the menu).
    pub(super) fn can_delete_segment(&self) -> bool {
        self.tracks[1].is_some() && Self::delete_target(&self.edit_snapshot(), self.delete_time(false)).is_ok()
    }

    /// Del / Shift+Del: deletes the segment under the mouse (else at the position line), leaving a gap or, with
    /// `ripple`, moving the later segments earlier by its length. `mouse` is false for menu actions.
    pub(super) fn delete_segment(&mut self, ripple: bool, mouse: bool) {
        if self.tracks[1].is_none() {
            self.error(tr("Open the second track to cut it."));
            return;
        }
        self.sync_edit();
        let k = match Self::delete_target(&self.edit, self.delete_time(mouse)) {
            Ok(k) => k,
            Err(e) => {
                self.error(e);
                return;
            }
        };
        let before = self.edit_snapshot();
        let source_end = self.tracks[1]
            .as_ref()
            .and_then(Track::duration)
            .map_or(f64::INFINITY, |d| crate::render::timeline_time(self.cfg.stretch_mode, self.ratio, d, 0.0));
        match self.edit.delete_segment(k, ripple, source_end) {
            Ok(length) => {
                let kind = if ripple { EditKind::DeleteSegmentClose(k) } else { EditKind::DeleteSegment(k) };
                self.history.record_new(kind, &before);
                self.gap_popup = None;
                if let Some(u) = self.last_cut {
                    if !self.edit.cuts.iter().any(|c| (c - u).abs() < 1e-9) {
                        self.last_cut = None;
                        self.jump_back = None;
                    }
                }
                self.recompute_active();
                let size = if length.is_finite() { format!(" ({length:.3} s)") } else { String::new() };
                let number = k + 1;
                self.info(if ripple {
                    trf!("Deleted segment {number}{size} and closed the gap", number, size)
                } else {
                    trf!("Deleted segment {number}{size}", number, size)
                });
            }
            Err(e) => self.error(e),
        }
    }

    // ---------------------------------------------------------------- playback

    /// P: plays from the mouse position, or from the position line when the mouse is not over the picture.
    /// Selects the play mode (as the combo does) and plays with it from the usual start point.
    fn play_mode(&mut self, mode: PlayMode) {
        self.cfg.play_mode = mode;
        self.play(Which::Both);
    }

    /// The tracks a play key needs (a message when they are not there) and the output's rate. `which` as given,
    /// with "both" turned into the second track alone in that play mode. Without an output, None: it is opened
    /// in the background and the play (of a stretch from `start`, or until stopped) waits for it.
    fn play_setup(&mut self, which: Which, start: Option<f64>) -> Option<(Which, render::Tracks, u32)> {
        let which = continuous::resolve_which(which, self.cfg.play_mode);
        let tracks = self.sources();
        let needed = match which {
            Which::Original => tracks[0].is_some(),
            Which::Second => tracks[1].is_some(),
            Which::Both => tracks.iter().any(Option::is_some),
        };
        if !needed {
            if which == Which::Original && self.original_waiting() {
                self.error(tr("The original waits for the downmix choice."));
            } else {
                self.error(tr("Open the track to play it."));
            }
            return None;
        }
        let Some(out_rate) = self.player.as_ref().map(|p| p.rate()) else {
            let wanted = match start {
                Some(start) => playback::Wanted::Stretch { which, start },
                None => playback::Wanted::Continuous,
            };
            let ctx = self.ctx_handle();
            self.sound.request(wanted, move || playback::Player::open(move || ctx.request_repaint()));
            self.ctx.request_repaint_after(playback::SLOW_OPEN);
            return None;
        };
        Some((which, tracks, out_rate))
    }

    /// Takes in the output when it has been opened, and starts the play that waited for it.
    fn poll_sound(&mut self) {
        match self.sound.poll() {
            Some(Ok((p, wanted))) => {
                if self.muted {
                    p.set_silent();
                } else {
                    p.set_volume_db(self.cfg.play_volume_db);
                }
                self.player = Some(p);
                match wanted {
                    Some(playback::Wanted::Stretch { which, start }) => self.play_at(which, start),
                    Some(playback::Wanted::Continuous) => self.play_continuous(),
                    None => {}
                }
            }
            Some(Err(e)) => self.error(e),
            None => {}
        }
        match self.sound.slow(Instant::now()) {
            playback::Slow::Say => self.info(tr("Waiting for the sound device")),
            playback::Slow::Later(after) => self.ctx.request_repaint_after(after),
            playback::Slow::No => {}
        }
    }

    fn play(&mut self, which: Which) {
        self.play_at(which, self.hover_t.unwrap_or(self.pos));
    }

    /// Plays a stretch of `play_seconds` from timeline time `start` (or, while playing until stopped, changes
    /// what is heard).
    fn play_at(&mut self, which: Which, start: f64) {
        self.sync_edit();
        if self.play_rx.is_some() || self.vid.play_wait.is_some() {
            return;
        }
        let Some((which, tracks, out_rate)) = self.play_setup(which, Some(start)) else { return };
        if let Some(c) = self.cont.as_mut() {
            // Playing until stopped: what is heard changes, the playing goes on.
            c.which = which;
            return;
        }
        let req = playback::Request {
            tracks,
            start,
            seconds: self.cfg.play_seconds,
            out_rate,
            which,
            edit: self.edit.clone(),
            ratio: self.ratio,
            mode: self.cfg.stretch_mode,
            split: self.cfg.play_mode == PlayMode::Split,
        };
        self.video_prepare_play(req.start);
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = self.ctx_handle();
        std::thread::spawn(move || {
            let frames = playback::render(&req);
            let _ = tx.send((frames, req.start));
            ctx.request_repaint();
        });
        self.play_range = Some((start, start + self.cfg.play_seconds));
        self.play_rx = Some(rx);
    }

    fn poll_play(&mut self) {
        self.poll_sound();
        self.poll_cont();
        let Some(rx) = &self.play_rx else { return };
        match rx.try_recv() {
            Ok((frames, start)) => {
                self.play_rx = None;
                // With the video preview the sound waits for the first picture.
                if let Some((frames, start)) = self.video_hold_sound(frames, start) {
                    self.start_sound(frames, start);
                }
            }
            Err(crossbeam_channel::TryRecvError::Empty) => {}
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                self.play_rx = None;
                self.play_range = None;
            }
        }
    }

    /// Starts the sound of a rendered stretch that starts at timeline time `start`.
    fn start_sound(&mut self, frames: Vec<[f32; 2]>, start: f64) {
        if let Some(p) = &self.player {
            self.play_range = Some((start, start + frames.len() as f64 / p.rate() as f64));
            p.play(frames);
            self.play_start = start;
            self.mpv_sound_started(start);
        }
    }

    /// Releases the sound that waits for the first video picture.
    fn poll_video_wait(&mut self) {
        if let Some((frames, start)) = self.video_poll_wait() {
            if self.cont.is_some() {
                self.cont_go(start);
            } else {
                self.start_sound(frames, start);
            }
        }
    }

    /// Something plays, or is being prepared (waiting for the output, rendered, or waiting for the first picture).
    pub(super) fn preparing_or_playing(&self) -> bool {
        self.play_position().is_some() || self.play_rx.is_some() || self.vid.play_wait.is_some() || self.cont.is_some() || self.sound.waiting()
    }

    /// Seconds played, while something plays.
    fn play_position(&self) -> Option<f64> {
        self.player.as_ref().and_then(|p| p.position())
    }

    fn stop_play(&mut self) {
        self.play_range = None;
        self.play_rx = None;
        // A play that waits for the output does not start any more.
        self.sound.forget();
        // Dropping the handle ends the rendering thread.
        self.cont = None;
        self.video_stop();
        if let Some(p) = &self.player {
            p.stop();
        }
    }

    // ---------------------------------------------------------------- export

    /// Ctrl+E: opens the export window.
    fn export_dialog(&mut self) {
        if self.exporting.is_some() {
            return;
        }
        self.sync_edit();
        let Some(track) = self.tracks[1].as_ref() else {
            self.error(tr("Open the second track to export it."));
            return;
        };
        if self.original_waiting() {
            self.error(tr("The original waits for the downmix choice."));
            return;
        }
        if self.tools.is_none() {
            self.error(tr("ffmpeg was not found."));
            return;
        }
        let needs_sox = self.cfg.stretch_mode != StretchMode::Untouched || pitch::applied_cents(self.cfg.stretch_mode, self.edit.pitch_cents) != 0.0;
        if needs_sox && self.tools.as_ref().is_some_and(|t| t.sox.is_none()) {
            self.error_download(tr("sox was not found: download it with Tools setup, or put it next to hdsync or add it to PATH."));
            return;
        }
        let mut settings = export::Settings::from_config(&self.cfg);
        settings.fit(track.stream.channels as usize, &track.stream.layout, track.stream.sample_rate);
        self.export_settings = settings;
        self.show_export = true;
    }

    /// "Export..." of the export window: asks for the file and starts the export.
    fn export_save_dialog(&mut self) {
        if self.exporting.is_some() {
            return;
        }
        self.sync_edit();
        let Some(track) = self.tracks[1].as_ref() else {
            self.error(tr("Open the second track to export it."));
            return;
        };
        let Some(tools) = self.tools.clone() else {
            self.error(tr("ffmpeg was not found."));
            return;
        };
        let settings = self.export_settings.clone();
        settings.store(&mut self.cfg);
        let (label, ext) = match self.frames() {
            Some(grid) => (frame_edit::codec_label(grid.codec), grid.codec.extension()),
            None => (settings.format.label(), settings.format.extension()),
        };
        let stem = track.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let mut dialog = rfd::FileDialog::new()
            .set_title(tr("Export the cut second track"))
            .add_filter(label, &[ext])
            .set_file_name(format!("{stem}_cut.{ext}"));
        if let Some(dir) = track.path.parent() {
            dialog = dialog.set_directory(dir);
        }
        let Some(mut output) = dialog.save_file() else { return };
        if output.extension().is_none() {
            output.set_extension(ext);
        }
        let mut job = self.export_job(output.clone());
        job.settings = settings;
        let list = export::project_path(&output, &job.input);
        // Nothing that is read may be written over, neither by the export nor by the project file.
        let mut inputs = vec![job.input.as_path()];
        inputs.extend(job.original.as_ref().map(|o| o.0.as_path()));
        inputs.extend(self.video_external_path());
        if export::overwrites_input(&output, &list, &inputs) {
            self.error(tr("The output must not be one of the opened files"));
            return;
        }
        if let Err(e) = std::fs::write(&list, export::project_text(&job, &self.list_meta())) {
            self.error(trf!("Cannot write {file}: {error}", file = list.display(), error = e));
            return;
        }
        self.set_baseline(true);
        match export::start(&tools, job, self.ctx_handle()) {
            Ok(running) => {
                self.show_export = false;
                self.info(trf!("Exporting to {file}", file = output.display()));
                self.exporting = Some(running);
            }
            Err(e) => self.error(e),
        }
    }

    /// The export of the second track (which must be open) to `output`.
    fn export_job(&self, output: PathBuf) -> export::Job {
        let track = self.tracks[1].as_ref().expect("second track");
        export::Job {
            input: track.path.clone(),
            stream: track.stream.clone(),
            mode: self.cfg.stretch_mode,
            factor: self.ratio,
            edit: self.edit.clone(),
            output,
            duration: track.duration(),
            original: self.tracks[0].as_ref().map(|t| (t.path.clone(), t.stream.clone())),
            fill_downmix: self.fill_downmix,
            original_mix: self.tracks[0].as_ref().filter(|t| !t.awaiting_downmix).map(|t| t.source.clone()),
            settings: export::Settings::from_config(&self.cfg),
            frames: self.frames(),
            frame_based: self.cfg.frame_based,
            fill_grid: self.fill_copy().map(|f| f.grid),
            frame_copy_fills: self.cfg.frame_copy_fills,
        }
    }

    fn list_meta(&self) -> export::ListMeta {
        export::ListMeta { fps_in: self.cfg.input_fps.clone(), fps_out: self.cfg.output_fps.clone(), pos: self.pos, video: self.video_external_path().map(Path::to_path_buf) }
    }

    /// Ctrl+Shift+E: writes only the project file. Returns whether it was written.
    pub(super) fn export_project_dialog(&mut self) -> bool {
        self.sync_edit();
        let Some(track) = self.tracks[1].as_ref() else {
            self.error(tr("Open the second track to write its project."));
            return false;
        };
        let known = self.project_path.as_deref();
        let default = known
            .and_then(|p| p.file_name())
            .map(PathBuf::from)
            .unwrap_or_else(|| project::project_path_for(&track.path, Path::new("")));
        let mut dialog = rfd::FileDialog::new()
            .set_title(tr("Write the project"))
            .add_filter(tr("Project"), &[project::PROJECT_EXT])
            .set_file_name(default.to_string_lossy().into_owned());
        if let Some(dir) = known.and_then(Path::parent).filter(|d| d.is_dir()).or_else(|| track.path.parent()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.save_file() else { return false };
        self.write_project(path)
    }

    /// Writes the project to its own file, or asks for one. Returns whether it was written.
    pub(super) fn save_project(&mut self) -> bool {
        match self.project_path.clone() {
            Some(path) => self.write_project(path),
            None => self.export_project_dialog(),
        }
    }

    fn write_project(&mut self, path: PathBuf) -> bool {
        self.sync_edit();
        if self.tracks[1].is_none() {
            self.error(tr("Open the second track to write its project."));
            return false;
        }
        let video = self.video_external_path();
        if self.tracks.iter().flatten().map(|t| t.path.as_path()).chain(video).any(|p| export::same_file(&path, p)) {
            self.error(tr("The output must not be one of the opened files"));
            return false;
        }
        let job = self.export_job(path.clone());
        match std::fs::write(&path, export::project_text(&job, &self.list_meta())) {
            Ok(()) => {
                self.info(trf!("Wrote project {file}", file = path.display()));
                self.project_path = Some(path);
                self.set_baseline(true);
                true
            }
            Err(e) => {
                self.error(trf!("Cannot write {file}: {error}", file = path.display(), error = e));
                false
            }
        }
    }

    // ---------------------------------------------------------------- project files

    pub(super) fn open_project_dialog(&mut self) {
        let mut dialog = rfd::FileDialog::new().set_title(tr("Open project")).add_filter(tr("Project"), &[project::PROJECT_EXT]).add_filter(tr("All files"), &["*"]);
        if !self.cfg.last_dir.is_empty() && Path::new(&self.cfg.last_dir).is_dir() {
            dialog = dialog.set_directory(&self.cfg.last_dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_project(&path);
        }
    }

    /// The part of opening a project that changes the app, once its files are read and probed (see
    /// `opening::load_project`): both tracks with their stored streams, the stretch settings, the cuts and the position.
    /// Returns a warning (the stored external video could not be opened) when the rest was opened.
    fn apply_project(&mut self, load: opening::ProjectLoad, list: &Path) -> Result<Option<String>, String> {
        let project = load.project;
        // The downmix choice comes from the file (none: asked when needed). The second track goes first, and an
        // old original is dropped, so the original is decoded once, matched to the new second track.
        self.fill_downmix = project.original_downmix;
        if load.original.is_some() {
            if let Some(old) = self.tracks[0].take() {
                self.cache.forget_source(old.source.id());
            }
        }
        for (slot, track) in [(1, Some(load.second)), (0, load.original)] {
            if let Some(t) = track {
                if let Some(dir) = t.path.parent() {
                    self.cfg.last_dir = dir.to_string_lossy().into_owned();
                }
                self.load_track_keep_choice(slot, t.path, t.id, t.stream, false);
            }
        }
        self.refresh_sources();
        if self.tracks[1].is_none() {
            return Err(tr("the second track could not be opened").into());
        }
        // Opening the second track cleared the cuts: apply the edit now that both tracks are set.
        self.cfg.stretch_mode = project.stretch_mode;
        self.cfg.frame_based = project.frame_based;
        self.cfg.frame_copy_fills = project.frame_copy_fills;
        self.cfg.input_fps = project.fps_in;
        self.cfg.output_fps = project.fps_out;
        self.update_ratio();
        self.clear_cuts();
        self.history.clear();
        self.edit = project.edit;
        self.pos = project.pos;
        self.recompute_active();
        if let (Some((path, info)), true) = (load.video, self.tracks[0].is_some()) {
            self.video_set_external(path, info);
        }
        self.project_path = Some(list.to_path_buf());
        self.set_baseline(true);
        Ok(load.video_error)
    }

    fn poll_export(&mut self) {
        let Some(job) = &self.exporting else { return };
        let result = match job.rx.try_recv() {
            Ok(r) => r,
            Err(crossbeam_channel::TryRecvError::Empty) => {
                self.ctx.request_repaint_after(Duration::from_millis(200));
                return;
            }
            Err(crossbeam_channel::TryRecvError::Disconnected) => Err(tr("export thread ended unexpectedly").to_owned()),
        };
        let output = job.output.clone();
        self.exporting = None;
        match result {
            Ok(done) if done.frame.is_some() => {
                let report = done.frame.unwrap();
                let lines = report.lines();
                for l in &lines {
                    crate::console::log(l);
                }
                self.info(trf!("Exported {file} ({time}). {summary}", file = output.display(), time = canvas::format_time(done.seconds, true), summary = lines[0]));
                self.frame_report = Some(report);
            }
            Ok(done) => {
                let time = canvas::format_time(done.seconds, true);
                let mut text = trf!("Exported {file} ({time})", file = output.display(), time);
                if done.over > 0 {
                    let peak = 20.0 * (done.out_peak as f64).log10();
                    let n = thousands(done.over);
                    let peak = format!("{peak:+.1}");
                    text += ", ";
                    if done.clips {
                        text += &trf!("{count} samples clipped (peak {peak} dBFS)", count = n, peak);
                    } else {
                        text += &trf!("{count} samples over full scale (peak {peak} dBFS)", count = n, peak);
                    }
                }
                if let Some(note) = done.note {
                    text += ", ";
                    text += &trf!("normalized: {note}", note);
                }
                if done.over > 0 {
                    self.error(format!("{text}: {}", done.advice));
                } else {
                    self.info(text);
                }
            }
            Err(e) if e == "cancelled" => self.info(tr("Export cancelled")),
            Err(e) => self.error(trf!("Export failed: {error}", error = e)),
        }
    }

    fn cancel_export(&mut self) {
        if let Some(job) = &self.exporting {
            job.progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    // ---------------------------------------------------------------- search

    /// Why a search cannot start now (None: it can).
    fn search_blocker(&self) -> Option<&'static str> {
        if self.tracks.iter().any(Option::is_none) {
            return Some(tr("Open two tracks to search for the delay."));
        }
        if self.original_waiting() {
            return Some(tr("The original waits for the downmix choice."));
        }
        if self.searching.is_some() {
            return Some(tr("A search is running"));
        }
        if self.pitch_matching.is_some() {
            return Some(tr("Matching the pitch is running"));
        }
        None
    }

    /// The seconds per column of a search of `kind`.
    fn search_step(&self, kind: SearchStep) -> f64 {
        match kind {
            SearchStep::View => self.step(),
            SearchStep::Millisecond => 0.001,
            SearchStep::Sample => 1.0 / self.tracks[0].as_ref().map_or(48000, |t| t.source.rate()) as f64,
        }
    }

    /// Searches the delay around timeline time `t`, for the segment at `t`, on a thread; `poll_search` applies the result.
    fn start_search_at(&mut self, kind: SearchStep, t: f64) {
        if let Some(why) = self.search_blocker() {
            self.error(why);
            return;
        }
        let step = self.search_step(kind);
        let window = self.search_window();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let cache = self.cache.clone();
        let tracks = self.sources();
        // The search works on the segment at `t` only (the one Shift + arrows would move).
        let k = self.edit.active_at(t);
        self.select_segment(k);
        self.search_segment = k;
        let mut view = self.view();
        view.pos = t;
        self.search_flash = Some((t, search::span_seconds(window, step), std::time::Instant::now(), Pick::Search(kind)));
        // The second track is compared as heard, with the pitch setting.
        view.edit = Edit { pitch_cents: self.edit.pitch_cents, ..Edit::new(self.offset) };
        let ctx = self.ctx_handle();
        std::thread::spawn(move || {
            let _ = tx.send(search::run(&cache, &tracks, &view, step, window));
            ctx.request_repaint();
        });
        self.searching = Some(rx);
    }

    fn poll_search(&mut self) {
        let Some(rx) = &self.searching else { return };
        if let Ok(result) = rx.try_recv() {
            self.searching = None;
            match result {
                Ok(found) => {
                    let delta = found.delta;
                    self.select_segment(self.search_segment);
                    self.record_new(EditKind::Search);
                    self.offset += delta;
                    let mut snapped = false;
                    if let Some(grid) = self.frames() {
                        self.offset = grid.snap_offset(self.offset);
                        snapped = true;
                    }
                    let delay = format!("{:+.3}", -delta * 1000.0);
                    self.info(if snapped {
                        trf!("Search moved the second track by {delay} ms (snapped to frames)", delay)
                    } else {
                        trf!("Search moved the second track by {delay} ms", delay)
                    });
                }
                Err(e) => self.error(e),
            }
        }
    }

    // ---------------------------------------------------------------- frame-based editing

    /// The second track's frame grid while frame-based editing is active: switched on, Untouched mode and the grid read.
    pub(super) fn frames(&self) -> Option<crate::frames::FrameGrid> {
        match &self.frame_grid {
            FrameGridState::Ready(g) if self.cfg.frame_based && self.cfg.stretch_mode == StretchMode::Untouched => Some(*g),
            _ => None,
        }
    }

    /// Starts reading the frame grid of the track in `slot` (0 the original, 1 the second track) on a thread.
    fn probe_track(&self, slot: usize) -> FrameGridState {
        let Some(track) = &self.tracks[slot] else { return FrameGridState::None };
        let Some(tools) = self.tools.clone() else { return FrameGridState::Failed(tr("ffmpeg was not found").into()) };
        let (path, stream) = (track.path.clone(), track.stream.clone());
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = self.ctx_handle();
        std::thread::spawn(move || {
            let _ = tx.send(crate::frames::probe_grid(&tools, &path, &stream));
            ctx.request_repaint();
        });
        FrameGridState::Probing(rx)
    }

    /// Starts reading the frame grids when the second track or the original changed (opened, replaced, swapped,
    /// closed), takes up the results, snaps the edit when frame mode becomes active (see `snap_to_frames`) and makes
    /// the original's gain and compressor neutral when copying its frames into the fills becomes possible.
    fn poll_frame_grid(&mut self) {
        let id = self.tracks[1].as_ref().map(|t| t.source.id());
        if id != self.frame_grid_id {
            // Dropping the old state drops a running probe's receiver: its result is ignored.
            self.frame_grid_id = id;
            self.frame_grid = self.probe_track(1);
        }
        let orig_id = self.tracks[0].as_ref().map(|t| t.source.id());
        if orig_id != self.orig_frame_grid_id {
            self.orig_frame_grid_id = orig_id;
            self.orig_frame_grid = self.probe_track(0);
        }
        self.frame_grid.poll();
        self.orig_frame_grid.poll();
        let active = self.frames().is_some();
        if active && !self.frames_were_active {
            self.snap_to_frames(false);
        }
        self.frames_were_active = active;
        self.update_fill_copy();
    }

    /// The toolbar's Frame-based button: switches frame mode on or off (snapping when it goes on).
    pub(super) fn set_frame_based(&mut self, on: bool) {
        self.cfg.frame_based = on;
        let active = self.frames().is_some();
        if active && !self.frames_were_active {
            self.snap_to_frames(true);
        }
        self.frames_were_active = active;
    }

    /// Why the fills cannot be copied from the original's frames now (None: they can, as soon as the Copy fills toggle
    /// is on). The original plays at `u = t`, so its frames have to line up with the output's.
    pub(super) fn fill_copy_blocker(&self) -> Option<String> {
        let Some(grid) = self.frames() else { return Some(tr("Frame-based editing is off").into()) };
        let (Some(orig), Some(second)) = (self.tracks[0].as_ref(), self.tracks[1].as_ref()) else {
            return Some(tr("Open the original track first").into());
        };
        if orig.awaiting_downmix {
            return Some(tr("The original waits for the downmix choice").into());
        }
        let g0 = match &self.orig_frame_grid {
            FrameGridState::Ready(g) => g,
            FrameGridState::Probing(_) => return Some(tr("Reading the original's frames\u{2026}").into()),
            FrameGridState::Failed(e) => return Some(trf!("The original's frames cannot be used: {error}", error = e)),
            FrameGridState::None => return Some(tr("Open the original track first").into()),
        };
        if g0.codec != grid.codec {
            return Some(trf!("The original is {original} and the second track {second}: the codecs have to be the same", original = frame_edit::codec_label(g0.codec), second = frame_edit::codec_label(grid.codec)));
        }
        if g0.rate != grid.rate {
            return Some(trf!("The sample rates differ (original {original} Hz, second track {second} Hz)", original = g0.rate, second = grid.rate));
        }
        if g0.samples != grid.samples {
            return Some(trf!("The frame lengths differ (original {original} samples, second track {second})", original = g0.samples, second = grid.samples));
        }
        // The same channels as they are: the original is not downmixed to the second track's layout.
        let (a, b) = (&orig.stream, &second.stream);
        if a.channels != b.channels || a.layout != b.layout {
            return Some(trf!("The channel layouts differ (original {original}, second track {second}): the original would be downmixed", original = crate::ffmpeg::layout_label(&a.layout, a.channels), second = crate::ffmpeg::layout_label(&b.layout, b.channels)));
        }
        // Both are AAC-LC when both grids were read (the probe refuses other profiles).
        let d = grid.duration();
        let into = g0.phase.rem_euclid(d);
        if into.min(d - into) > 0.5 / g0.rate as f64 {
            return Some(trf!("The original's frames do not line up with the output's (its frames start {offset} ms into the grid)", offset = format!("{:.2}", into * 1000.0)));
        }
        None
    }

    /// The original's frames for the fills when copying them is switched on and possible.
    pub(super) fn fill_copy(&self) -> Option<crate::frames::FillSource> {
        if !self.cfg.frame_copy_fills || self.fill_copy_blocker().is_some() {
            return None;
        }
        let FrameGridState::Ready(g) = &self.orig_frame_grid else { return None };
        let len = self.tracks[0].as_ref().and_then(Track::duration)?;
        Some(crate::frames::FillSource { grid: *g, frames: (((len - g.phase) / g.duration()).floor().max(0.0)) as usize + g.lead })
    }

    /// The Copy fills toggle.
    pub(super) fn set_frame_copy_fills(&mut self, on: bool) {
        self.cfg.frame_copy_fills = on;
        self.update_fill_copy();
    }

    /// When copying the fills from the original's frames becomes possible (and is on), its gain and compressor
    /// become neutral (the copied frames are the original's samples), as one undo step.
    fn update_fill_copy(&mut self) {
        let active = self.fill_copy().is_some();
        if active && !self.fill_copy_was_active {
            self.sync_edit();
            let fx = self.edit.original_fx;
            if fx.gain_db != 0.0 || fx.drc {
                let before = self.edit_snapshot();
                self.history.record_new(EditKind::CopyFillsFromOriginal, &before);
                self.edit.original_fx.gain_db = 0.0;
                self.edit.original_fx.drc = false;
                self.info(tr("The original's gain and compressor are neutral now: its fills are copied from its frames"));
            }
        }
        self.fill_copy_was_active = active;
    }

    /// Puts the delays and cuts of the second track on its frames, as one undo step (only when something changes).
    /// `announce`: also say so when nothing moved.
    fn snap_to_frames(&mut self, announce: bool) {
        let Some(grid) = self.frames() else { return };
        self.sync_edit();
        let before = self.edit_snapshot();
        let mut edit = before.clone();
        let moved = frame_edit::snap_edit(&mut edit, &grid);
        if edit == before {
            if announce {
                self.info(tr("Already on frames"));
            }
            return;
        }
        self.history.record_new(EditKind::SnapToFrames, &before);
        self.edit = edit;
        self.gap_popup = None;
        self.pick = None;
        if let Some(u) = self.last_cut {
            if !self.edit.cuts.iter().any(|c| (c - u).abs() < 1e-9) {
                self.last_cut = None;
                self.jump_back = None;
            }
        }
        self.recompute_active();
        self.info(trf!("Snapped to frames ({codec}, {frame} ms): moved by up to {moved} ms", codec = frame_edit::codec_label(grid.codec), frame = format!("{:.2}", grid.duration() * 1000.0), moved = format!("{:.2}", moved * 1000.0)));
    }

    /// Moves the active segment by `delta` seconds (a Shift move): in frame mode by whole frames (at least one).
    pub(super) fn shift_offset(&mut self, delta: f64) {
        match self.frames() {
            Some(grid) => {
                let n = frame_edit::frame_steps(delta, grid.duration());
                self.offset = grid.snap_offset(self.offset + n * grid.duration());
            }
            None => self.offset += delta,
        }
    }

    /// The delay a reset sets: none, or in frame mode the nearest to none that is on the frames.
    pub(super) fn reset_offset(&mut self) {
        self.offset = self.frames().map_or(0.0, |g| g.snap_offset(0.0));
    }

    // ---------------------------------------------------------------- pitch

    /// Why "Match pitch to original" cannot run now (None: it can).
    pub(super) fn pitch_blocker(&self) -> Option<&'static str> {
        if self.frames().is_some() {
            return Some(tr("Pitch is not used in frame-based editing"));
        }
        if self.cfg.stretch_mode == StretchMode::TimeStretch {
            return Some(tr("Pitch is not used in Time-stretch mode"));
        }
        if self.tracks.iter().any(Option::is_none) {
            return Some(tr("Open both tracks first"));
        }
        if self.original_waiting() {
            return Some(tr("The original waits for the downmix choice"));
        }
        if self.searching.is_some() {
            return Some(tr("A search is running"));
        }
        if self.pitch_matching.is_some() {
            return Some(tr("Matching the pitch is running"));
        }
        None
    }

    /// Measures the pitch difference of the tracks over the span of a search, around timeline time `centre` and for
    /// the segment there, on a thread; `poll_pitch_match` applies the result.
    fn start_pitch_match_at(&mut self, centre: f64) {
        if let Some(why) = self.pitch_blocker() {
            self.error(why);
            return;
        }
        let k = self.edit.active_at(centre);
        self.select_segment(k);
        let span = search::span_seconds(self.search_window(), self.step());
        self.search_flash = Some((centre, span, std::time::Instant::now(), Pick::MatchPitch));
        let mut view = self.view();
        view.edit = Edit::new(self.offset);
        let tracks = self.sources();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = self.ctx_handle();
        std::thread::spawn(move || {
            let _ = tx.send(pitch::run(&tracks, &view, centre, span));
            ctx.request_repaint();
        });
        self.pitch_matching = Some(rx);
    }

    /// Applies the result of the pitch match: the setting becomes the found shift (one undo step).
    fn poll_pitch_match(&mut self) {
        let Some(rx) = &self.pitch_matching else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.pitch_matching = None;
        match result {
            Ok(found) => {
                let cents = pitch::clamp_cents(found.cents);
                self.record_new(EditKind::Pitch);
                self.edit.pitch_cents = cents;
                self.info(trf!("Match pitch: {cents} cents ({percent}%)", cents = format!("{cents:+.2}"), percent = format!("{:+.2}", pitch::percent(cents))));
            }
            Err(e) => self.error(e),
        }
    }

    /// Why "Match to second track" cannot run now (None: it can).
    pub(super) fn match_blocker(&self) -> Option<&'static str> {
        let (Some(orig), Some(second)) = (self.tracks[0].as_ref(), self.tracks[1].as_ref()) else {
            return Some(tr("Open both tracks first"));
        };
        if orig.awaiting_downmix {
            return Some(tr("The original waits for the downmix choice"));
        }
        if self.fill_copy().is_some() {
            return Some(tr(FILL_COPY_FX_NOTE));
        }
        if [orig, second].iter().any(|t| t.progress.as_ref().is_some_and(|p| !p.is_finished())) {
            return Some(tr("Wait until both tracks are decoded"));
        }
        if self.matching.is_some() {
            return Some(tr("Matching is running"));
        }
        None
    }

    /// Matches the original's level within the timeline range `a..b` (see `match_fx`).
    fn start_match_between(&mut self, a: f64, b: f64) {
        if let Some(why) = self.match_blocker() {
            self.error(why);
            return;
        }
        self.search_flash = Some(((a + b) / 2.0, b - a, std::time::Instant::now(), Pick::MatchFx { start: None }));
        self.start_match_range((a, b));
    }

    /// Starts measuring both tracks within the timeline `range` on a background thread (see `match_fx`);
    /// `poll_match` applies the result.
    pub(super) fn start_match_range(&mut self, range: (f64, f64)) {
        if self.match_blocker().is_some() {
            return;
        }
        let (Some(orig), Some(second)) = (self.tracks[0].as_ref(), self.tracks[1].as_ref()) else { return };
        let (orig, second) = (orig.source.clone(), second.source.clone());
        let ids = [orig.id(), second.id()];
        let (edit, mode, ratio) = (self.edit_snapshot(), self.cfg.stretch_mode, self.ratio);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = crossbeam_channel::bounded(1);
        let (flag, ctx) = (cancel.clone(), self.ctx_handle());
        std::thread::spawn(move || {
            let _ = tx.send(match_fx::match_fx(orig.as_ref(), second.as_ref(), &edit, mode, ratio, range, &flag));
            ctx.request_repaint();
        });
        self.matching = Some(MatchJob { rx, cancel, ids });
    }

    fn poll_match(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.matching else { return };
        let current = [0, 1].map(|i| self.tracks[i].as_ref().filter(|t| !t.awaiting_downmix).map(|t| t.source.id()));
        if current != [Some(job.ids[0]), Some(job.ids[1])] {
            // A track was replaced, swapped, closed or a project opened: the result would not fit.
            job.cancel.store(true, Ordering::Relaxed);
            self.matching = None;
            return;
        }
        match job.rx.try_recv() {
            Ok(result) => {
                self.matching = None;
                match result {
                    Ok(m) => {
                        // One undo step, whatever was changed meanwhile.
                        self.record_new(EditKind::OriginalFx);
                        self.edit.original_fx = m.fx;
                        self.info(match_fx::describe(&m));
                    }
                    Err(e) if e == match_fx::CANCELLED => {}
                    Err(e) => self.error(e),
                }
            }
            Err(crossbeam_channel::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
            Err(crossbeam_channel::TryRecvError::Disconnected) => self.matching = None,
        }
    }

    fn poll_changelog(&mut self) {
        if let ChangelogState::Loading(rx) = &self.changelog {
            match rx.try_recv() {
                Ok((Err(e), None)) => self.changelog = ChangelogState::Failed(e),
                Ok((text, latest)) => self.changelog = ChangelogState::Loaded { text, latest },
                Err(crossbeam_channel::TryRecvError::Empty) => {}
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.changelog = ChangelogState::Failed(tr("fetch thread ended unexpectedly").to_owned());
                }
            }
        }
    }

    fn poll_update(&mut self, ctx: &egui::Context) {
        let UpdateState::Running { rx, progress, .. } = &self.update else { return };
        let cancelled = progress.cancel.load(Ordering::Relaxed);
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(crossbeam_channel::TryRecvError::Empty) => return,
            Err(crossbeam_channel::TryRecvError::Disconnected) => Err(tr("update thread ended unexpectedly").to_owned()),
        };
        match result {
            Ok(path) => {
                // Started on exit: unsaved changes or a running export can still stop the close.
                self.relaunch = Some(path);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                self.update = UpdateState::Idle;
            }
            Err(_) if cancelled => self.update = UpdateState::Idle,
            Err(e) => self.update = UpdateState::Failed(e),
        }
    }

    /// The released version to offer as an update, if any.
    fn update_version(&self) -> Option<String> {
        match &self.changelog {
            ChangelogState::Loaded { latest: Some(l), .. } => update_version(l),
            _ => None,
        }
    }

    fn start_update(&mut self, target: update::Target) {
        let Some(version) = self.update_version() else { return };
        let progress = update::Progress::new();
        let rx = update::start(target, version.clone(), progress.clone(), self.ctx_handle());
        self.update = UpdateState::Running { progress, version, rx };
    }

    fn start_changelog_fetch(&mut self) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = self.ctx_handle();
        std::thread::spawn(move || {
            let _ = tx.send(fetch_all());
            ctx.request_repaint();
        });
        self.changelog = ChangelogState::Loading(rx);
    }

    /// Applies a changed UI scale, font choice (also after "Reset to defaults") or language.
    fn apply_view(&mut self, ctx: &egui::Context) {
        if self.applied_scale != self.cfg.ui_scale {
            ctx.set_zoom_factor(self.cfg.ui_scale as f32 / 100.0);
            self.applied_scale = self.cfg.ui_scale;
        }
        let language_changed = self.applied_language != self.cfg.language;
        if language_changed {
            self.applied_language = self.cfg.language;
            i18n::set(self.cfg.language);
            ctx.request_repaint();
        }
        // The installed fonts depend on both.
        if language_changed || self.applied_font != self.cfg.font {
            self.applied_font = self.cfg.font;
            if let Some(problem) = icons::install_fonts(ctx, self.cfg.font, self.cfg.language) {
                self.error(problem);
            }
        }
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        if self.applied_theme != Some(self.cfg.theme) {
            ctx.set_theme(match self.cfg.theme {
                Theme::System => egui::ThemePreference::System,
                Theme::Dark => egui::ThemePreference::Dark,
                Theme::Light => egui::ThemePreference::Light,
            });
            self.applied_theme = Some(self.cfg.theme);
        }
    }

    /// Uses the ffmpeg in `dir` (manual mode) if it and ffprobe really are there; otherwise changes nothing.
    pub(super) fn choose_ffmpeg_dir(&mut self, ctx: &egui::Context, dir: PathBuf) {
        let found = ffmpeg::locate(ToolsMode::Manual, &dir.to_string_lossy(), &self.cfg.sox_path).filter(|t| t.ffmpeg.parent() == Some(dir.as_path()));
        match found {
            Some(tools) => {
                self.cfg.ffmpeg_path = dir.to_string_lossy().into_owned();
                self.cfg.tools_mode = ToolsMode::Manual;
                self.tools = Some(tools);
                self.save_config(ctx, true);
                self.info(trf!("Using ffmpeg from {folder}", folder = dir.display()));
            }
            None => self.error(trf!("No working ffmpeg and ffprobe in {folder}", folder = dir.display())),
        }
    }

    fn save_config(&mut self, ctx: &egui::Context, force: bool) {
        // Not `inner_rect`: it is None on Wayland, which never reports window positions.
        let size = ctx.input(|i| if i.viewport().minimized == Some(true) { None } else { i.raw.screen_rect });
        if let Some(rect) = size {
            // Points shrink with the zoom factor; store the size at 100% so it is the same physical size after a restart.
            let zoom = ctx.zoom_factor();
            self.cfg.window_width = (rect.width() * zoom).round();
            self.cfg.window_height = (rect.height() * zoom).round();
        }
        if self.cfg != self.saved_cfg && (force || self.last_save.elapsed() > Duration::from_secs(1)) {
            if let Err(e) = self.cfg.save() {
                if force {
                    eprintln!("cannot save config: {e}");
                } else {
                    self.error(trf!("Cannot save config.toml: {error}", error = e));
                }
            }
            self.saved_cfg = self.cfg.clone();
            self.last_save = Instant::now();
        }
    }
}


impl eframe::App for PitchApp {
    // Not in `ui`, which is not called while the window is hidden (minimized).
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if crate::console::quit_requested() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.guard_close(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        #[cfg(debug_assertions)]
        let _timer = SlowFrame(Instant::now());
        icons::set_icon_style(self.cfg.icons);
        let ctx = ui.ctx().clone();
        self.apply_theme(&ctx);
        self.apply_view(&ctx);
        self.poll_frame_grid();
        self.poll_search();
        self.poll_pitch_match();
        self.poll_match(&ctx);
        self.poll_export();
        self.poll_play();
        self.poll_video_wait();
        self.poll_changelog();
        self.poll_update(&ctx);
        self.poll_tools_window(&ctx);
        self.handle_dropped_files(&ctx);
        #[cfg(target_os = "macos")]
        self.open_dropped(crate::macos_open::take());
        // What the background threads finished opening (a file with several audio streams asks first).
        self.poll_opening();
        self.handle_keys(&ctx);
        self.sync_edit();

        egui::Panel::top("menu").show(ui, |ui| {
            self.menu_bar(ui);
        });
        let toolbar_frame = egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(8, 4));
        egui::Panel::top("toolbar").frame(toolbar_frame).resizable(false).show(ui, |ui| {
            self.toolbar(ui);
        });
        self.sync_edit();
        egui::Panel::bottom("message").exact_size(26.0).show(ui, |ui| self.message_bar(ui));
        egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
            self.canvas(ui);
        });
        self.windows(&ctx);
        self.video_window(&ctx);
        self.cont_after_ui();
        self.save_config(&ctx, false);
        #[cfg(debug_assertions)]
        self.debug_screenshot(&ctx);
    }

    fn on_exit(&mut self) {
        self.mpv_shutdown();
        self.stop_export();
        let ctx = self.ctx.clone();
        self.save_config(&ctx, true);
        if let Some(path) = self.relaunch.take() {
            update::relaunch(&path);
        }
    }
}

/// Debug builds: logs a UI frame that took more than 250 ms.
#[cfg(debug_assertions)]
struct SlowFrame(Instant);

#[cfg(debug_assertions)]
impl Drop for SlowFrame {
    fn drop(&mut self) {
        let t = self.0.elapsed();
        if t > Duration::from_millis(250) {
            eprintln!("slow frame: {} ms", t.as_millis());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_end_is_the_later_known_end() {
        assert_eq!(timeline_end(Some(10.0), None), Some(10.0));
        assert_eq!(timeline_end(None, Some(7.0)), Some(7.0));
        assert_eq!(timeline_end(Some(10.0), Some(7200.0)), Some(7200.0));
        assert_eq!(timeline_end(Some(10.0), Some(7.0)), Some(10.0));
        assert_eq!(timeline_end(None, None), None);
    }

    #[test]
    fn keys_in_each_action_mode() {
        use crate::config::ActionAt::{Click, Mouse, Position};
        let s = Pick::Search(SearchStep::View);
        // Where you click: arm, cancel with the same key, switch with another.
        assert_eq!(key_action(Click, None, Pick::Cut), KeyAction::Arm(Pick::Cut));
        assert_eq!(key_action(Click, Some(Pick::Cut), Pick::Cut), KeyAction::Cancel);
        assert_eq!(key_action(Click, Some(Pick::Cut), s), KeyAction::Arm(s));
        assert_eq!(key_action(Click, Some(s), Pick::Search(SearchStep::Sample)), KeyAction::Arm(Pick::Search(SearchStep::Sample)));
        assert_eq!(key_action(Click, Some(s), Pick::MatchPitch), KeyAction::Arm(Pick::MatchPitch));
        // The other modes act at once and never cancel.
        for at in [Mouse, Position] {
            assert_eq!(key_action(at, None, s), KeyAction::Now(s));
            assert_eq!(key_action(at, Some(s), s), KeyAction::Now(s));
            assert_eq!(key_action(at, None, Pick::MatchPitch), KeyAction::Now(Pick::MatchPitch));
        }
    }

    #[test]
    fn opening_resets_the_fx_only_for_another_track() {
        use std::path::Path;
        let a = Path::new("/a.mkv");
        assert!(opening_resets_fx(None, a, 1));
        assert!(!opening_resets_fx(Some((a, 1)), a, 1));
        assert!(opening_resets_fx(Some((a, 1)), a, 2));
        assert!(opening_resets_fx(Some((a, 1)), Path::new("/b.mkv"), 1));
    }

    #[test]
    fn reset_of_the_original_fx_is_one_undo_step() {
        let mut history: History<Edit> = History::default();
        let mut edit = Edit::new(0.0);
        let same = edit.clone();
        assert!(!reset_fx_and_pitch(&mut edit, &same, &mut history));
        assert!(!history.can_undo());
        edit.original_fx = OriginalFx { gain_db: 4.0, drc: true, ratio: 8.0, ..OriginalFx::default() };
        let changed = edit.original_fx;
        let before = edit.clone();
        assert!(reset_fx_and_pitch(&mut edit, &before, &mut history));
        assert_eq!(edit.original_fx, OriginalFx::default());
        assert_eq!(history.undo_kind(), Some(EditKind::OriginalFx));
        let (back, kind) = history.undo(&edit).unwrap();
        assert_eq!((back.original_fx, kind), (changed, EditKind::OriginalFx));
        assert!(!history.can_undo());
    }

    #[test]
    fn reset_of_the_pitch_is_one_undo_step_with_the_fx() {
        let mut history: History<Edit> = History::default();
        // only the pitch is set: its own kind
        let mut edit = Edit::new(0.0);
        edit.pitch_cents = -71.5;
        let before = edit.clone();
        assert!(reset_fx_and_pitch(&mut edit, &before, &mut history));
        assert_eq!(edit.pitch_cents, 0.0);
        assert_eq!(history.undo_kind(), Some(EditKind::Pitch));
        let (back, _) = history.undo(&edit).unwrap();
        assert_eq!(back.pitch_cents, -71.5);
        // both are set: one step that brings both back
        history.clear();
        edit.pitch_cents = 20.0;
        edit.original_fx.gain_db = 3.0;
        let before = edit.clone();
        assert!(reset_fx_and_pitch(&mut edit, &before, &mut history));
        assert_eq!((edit.pitch_cents, edit.original_fx), (0.0, OriginalFx::default()));
        let (back, kind) = history.undo(&edit).unwrap();
        assert_eq!((back.pitch_cents, back.original_fx.gain_db, kind), (20.0, 3.0, EditKind::OriginalFx));
        assert!(!history.can_undo());
    }

    fn stream(channels: u32, layout: &str) -> AudioStream {
        AudioStream {
            audio_index: 0,
            codec: "x".into(),
            sample_rate: 48000,
            channels,
            layout: layout.into(),
            profile: String::new(),
            language: String::new(),
            title: String::new(),
            duration: None,
        }
    }

    #[test]
    fn original_plan() {
        let (o51, st, mono) = (stream(6, "5.1"), stream(2, "stereo"), stream(1, "mono"));
        let m = |d| OriginalPlan::Match(source::MatchTo { channels: 2, layout: "stereo".into(), downmix: d });
        assert_eq!(plan_original(&o51, None, None), OriginalPlan::Direct);
        assert_eq!(plan_original(&st, Some(&st), None), OriginalPlan::Direct);
        assert_eq!(plan_original(&o51, Some(&st), None), OriginalPlan::Ask);
        assert_eq!(OriginalPlan::Ask.decode(), (None, true));
        assert_eq!(OriginalPlan::Direct.decode(), (None, false));
        assert_eq!(plan_original(&o51, Some(&st), Some(FillDownmix::Dolby)), m(FillDownmix::Dolby));
        assert_eq!(plan_original(&o51, Some(&st), Some(FillDownmix::Ffmpeg)), m(FillDownmix::Ffmpeg));
        // no Dolby matrix for quad: ffmpeg without asking
        assert_eq!(plan_original(&stream(4, "quad"), Some(&st), None), m(FillDownmix::Ffmpeg));
        // fewer channels: ffmpeg without asking
        assert_eq!(plan_original(&mono, Some(&st), None), m(FillDownmix::Ffmpeg));
    }
}

/// 1234567 as "1,234,567".
fn thousands(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}
