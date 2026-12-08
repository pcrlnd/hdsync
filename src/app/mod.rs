use crate::config::{ColorScheme, Config, DecodeMode, FontChoice, Normalize, Theme};
use crate::ffmpeg::{self, AudioStream, Tools};
use crate::icons;
use crate::render::{self, Renderer, View};
use crate::search;
use crate::source::{self, OnDemandSource, PcmSource, Progress, SampleSource};
use crate::spectrum::ColumnCache;
use crate::update;
use crate::fps;
use crossbeam_channel::Receiver;
use eframe::egui::{self, Key, Rect, TextureHandle, TextureOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod canvas;
mod changelog;
mod colors;
mod input;
mod menus;
mod windows;

use canvas::{freq_window, step_seconds};
use changelog::{fetch_changelog, newer_version};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const MEDIA_EXTENSIONS: &[&str] = &[
    "ac3", "eac3", "ec3", "dts", "dtshd", "thd", "mlp", "truehd", "wav", "w64", "flac", "mka", "mkv", "mp4", "m4a",
    "mov", "ts", "m2ts", "mts", "vob", "mpg", "mpeg", "avi", "aac", "mp3", "mp2", "opus", "ogg", "wv", "aiff", "aif",
];

struct Track {
    path: PathBuf,
    name: String,
    stream: AudioStream,
    source: Arc<dyn SampleSource>,
    progress: Option<Arc<Progress>>,
    on_demand: Option<Arc<OnDemandSource>>,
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
    streams: Vec<AudioStream>,
    choice: usize,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum SearchStep {
    View,
    Millisecond,
    Sample,
}

#[derive(PartialEq)]
struct RenderKey {
    cols: usize,
    spec_rows: usize,
    env_rows: usize,
    view: View,
    ids: [Option<u64>; 2],
}

#[cfg(debug_assertions)]
struct DebugState {
    started: Instant,
    shot_path: Option<PathBuf>,
    requested: bool,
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
    toolbar_widths: [f32; 2],
    controls_widths: [f32; 2],
    start_view: bool,
    offset: f64,
    ratio: f64,
    cache: Arc<ColumnCache>,
    renderer: Renderer,
    texture: Option<TextureHandle>,
    generation: u64,
    shown_generation: u64,
    last_key: Option<RenderKey>,
    last_versions: [u64; 2],
    last_complete: bool,
    incomplete_since: Option<Instant>,
    last_submit: Instant,
    searching: Option<Receiver<Result<search::SearchResult, String>>>,
    message: Option<(String, bool, Instant)>,
    picker: Option<StreamPicker>,
    show_shortcuts: bool,
    show_about: bool,
    /// Custom colours window; only shown while the Custom scheme is selected.
    show_custom_colors: bool,
    /// Hue, saturation and value (0..1) of the three custom colours, kept so hue survives value 0 or saturation 0.
    custom_hsv: [[f32; 3]; 3],
    show_changelog: bool,
    changelog: ChangelogState,
    show_update: bool,
    update: UpdateState,
    logo: Option<TextureHandle>,
    applied_theme: Option<Theme>,
    applied_scale: u32,
    applied_font: FontChoice,
    zoom_accum: f32,
    last_area: Option<(Rect, usize)>,
}

enum ChangelogState {
    Idle,
    Loading(Receiver<Result<String, String>>),
    Loaded(String),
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




impl PitchApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let cfg = Config::load();
        let font_problem = icons::install_fonts(&cc.egui_ctx, cfg.font);
        cc.egui_ctx.set_zoom_factor(cfg.ui_scale as f32 / 100.0);
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let tools = ffmpeg::locate(&cfg.ffmpeg_path);
        let cache = Arc::new(ColumnCache::default());
        let logo = image::load_from_memory(include_bytes!("../../assets/icon-256.png")).ok().map(|img| {
            let img = img.to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            cc.egui_ctx.load_texture(
                "logo",
                egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()),
                TextureOptions::LINEAR,
            )
        });
        let (cfg_scale, cfg_font) = (cfg.ui_scale, cfg.font);
        let mut app = Self {
            bracket_keys: vec![(Key::F, true), (Key::G, false)],
            #[cfg(debug_assertions)]
            debug: DebugState {
                started: Instant::now(),
                shot_path: std::env::var_os("PITCHCOMPARE_DEBUG_SCREENSHOT").map(PathBuf::from),
                requested: false,
            },
            ctx: cc.egui_ctx.clone(),
            saved_cfg: cfg.clone(),
            ratio: 1.0,
            cfg,
            last_save: Instant::now(),
            tools,
            tracks: [None, None],
            pos: 0.0,
            toolbar_widths: [0.0, 0.0],
            controls_widths: [0.0, 0.0],
            start_view: true,
            offset: 0.0,
            renderer: Renderer::new(&cc.egui_ctx, cache.clone()),
            cache,
            texture: None,
            generation: 0,
            shown_generation: 0,
            last_key: None,
            last_versions: [0, 0],
            last_complete: true,
            incomplete_since: None,
            last_submit: Instant::now(),
            searching: None,
            message: None,
            picker: None,
            show_shortcuts: false,
            show_about: false,
            show_custom_colors: false,
            custom_hsv: [[0.0; 3]; 3],
            show_changelog: false,
            changelog: ChangelogState::Idle,
            show_update: false,
            update: UpdateState::Idle,
            logo,
            applied_theme: None,
            applied_scale: cfg_scale,
            applied_font: cfg_font,
            zoom_accum: 0.0,
            last_area: None,
        };
        if let Some(problem) = font_problem {
            app.error(problem);
        }
        app.update_ratio();
        update::cleanup_leftovers();
        app.start_changelog_fetch();
        #[cfg(debug_assertions)]
        {
            if let Ok(files) = std::env::var("PITCHCOMPARE_DEBUG_FILES") {
                for (slot, path) in files.split(';').filter(|p| !p.is_empty()).take(2).enumerate() {
                    app.open_path(slot, PathBuf::from(path));
                }
            }
            if let Some(pos) = std::env::var("PITCHCOMPARE_DEBUG_POS").ok().and_then(|v| v.parse::<f64>().ok()) {
                app.pos = pos;
            }
        }
        if app.tools.is_none() {
            app.error("ffmpeg and ffprobe were not found. Put them next to pitchcompare or in your PATH, or choose their folder in Decoding > ffmpeg folder…");
        }
        app
    }

    /// Debug builds only: save a screenshot once everything is drawn, then quit.
    #[cfg(debug_assertions)]
    fn debug_screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.debug.shot_path.clone() else { return };
        if self.debug.requested {
            return;
        }
        let loaded = self.tracks.iter().flatten().all(|t| t.progress.as_ref().is_none_or(|p| p.is_finished()));
        let any = self.tracks.iter().any(Option::is_some);
        let drawn = !any || (self.shown_generation == self.generation && self.generation > 0 && self.last_complete);
        if self.debug.started.elapsed() < Duration::from_millis(1500) || !loaded || !drawn {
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
        self.message = Some((text.into(), false, Instant::now()));
    }

    fn error(&mut self, text: impl Into<String>) {
        self.message = Some((text.into(), true, Instant::now()));
    }

    fn update_ratio(&mut self) {
        if let (Some(i), Some(o)) = (fps::parse(&self.cfg.input_fps), fps::parse(&self.cfg.output_fps)) {
            self.ratio = o / i;
        }
    }

    fn step(&self) -> f64 {
        step_seconds(self.cfg.zoom)
    }

    fn timeline_len(&self) -> Option<f64> {
        self.tracks[0].as_ref().or(self.tracks[1].as_ref()).and_then(Track::duration)
    }

    /// The custom scheme's colours: original, overlap, second track.
    fn custom_colors(&self) -> [egui::Color32; 3] {
        [self.cfg.custom_original, self.cfg.custom_overlap, self.cfg.custom_second].map(|c| egui::Color32::from_rgb(c.0[0], c.0[1], c.0[2]))
    }

    /// [original, overlap, second] colours of `scheme` for labels and menu samples.
    fn sample_colors(&self, scheme: ColorScheme, light: bool) -> [egui::Color32; 3] {
        scheme.sample_colors(light, self.custom_colors())
    }

    fn view(&self) -> View {
        let (u_lo, u_hi) = freq_window(self.cfg.freq_zoom, self.cfg.freq_scroll);
        let upfront = self.cfg.decode_mode == DecodeMode::Upfront;
        let gain_db = [0, 1].map(|i| {
            let Some(t) = self.tracks[i].as_ref().filter(|_| upfront) else { return 0.0 };
            match self.cfg.normalize {
                Normalize::Off => 0.0,
                Normalize::Peak => match t.source.peak().filter(|p| *p > 0.0) {
                    Some(p) => self.cfg.normalize_peak_db - 20.0 * p.log10(),
                    None => 0.0,
                },
                Normalize::Lufs => t.source.lufs().map_or(0.0, |l| self.cfg.normalize_lufs - l),
            }
        });
        View {
            pos: self.pos,
            offset: self.offset,
            step: self.step(),
            mode: self.cfg.stretch_mode,
            ratio: self.ratio,
            fmax: self.cfg.max_frequency as f64,
            log_freq: self.cfg.log_frequency,
            window_ms: self.cfg.fft_window_ms,
            brightness: self.cfg.brightness,
            envelope: self.cfg.envelope,
            gain_db,
            scheme: self.cfg.color_scheme,
            custom: self.custom_colors(),
            light: !self.ctx.global_style().visuals.dark_mode,
            low_at_top: self.cfg.low_frequencies_at_top,
            meter_down: self.cfg.meter_grows_down,
            meter_on_top: self.cfg.meter_on_top,
            u_lo,
            u_hi,
        }
    }

    fn sources(&self) -> render::Tracks {
        [
            self.tracks[0].as_ref().map(|t| t.source.clone()),
            self.tracks[1].as_ref().map(|t| t.source.clone()),
        ]
    }

    fn clamp_pos(&mut self) {
        let max = self.timeline_len().unwrap_or(f64::MAX);
        self.pos = self.pos.clamp(0.0, max.max(0.0));
    }

    // ---------------------------------------------------------------- files

    fn open_dialog(&mut self, slot: usize) {
        let title = if slot == 0 { "Open original track" } else { "Open second track" };
        let mut dialog = rfd::FileDialog::new()
            .set_title(title)
            .add_filter("Audio and video", MEDIA_EXTENSIONS)
            .add_filter("All files", &["*"]);
        if !self.cfg.last_dir.is_empty() && Path::new(&self.cfg.last_dir).is_dir() {
            dialog = dialog.set_directory(&self.cfg.last_dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_path(slot, path);
        }
    }

    fn open_path(&mut self, slot: usize, path: PathBuf) {
        if let Some(dir) = path.parent() {
            self.cfg.last_dir = dir.to_string_lossy().into_owned();
        }
        let Some(tools) = self.tools.clone() else {
            self.error("ffmpeg was not found, so files cannot be opened.");
            return;
        };
        match ffmpeg::probe(&tools, &path) {
            Ok(streams) if streams.len() == 1 => {
                let stream = streams.into_iter().next().unwrap();
                self.load_track(slot, path, stream);
            }
            Ok(streams) => self.picker = Some(StreamPicker { slot, path, streams, choice: 0 }),
            Err(e) => self.error(format!("{}: {e}", path.display())),
        }
    }

    fn make_source(&self, path: &Path, stream: &AudioStream, ctx: &egui::Context) -> Option<Track> {
        let tools = self.tools.as_ref()?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Some(match self.cfg.decode_mode {
            DecodeMode::Upfront => {
                let src: Arc<PcmSource> = source::start_upfront(tools, path, stream, self.cfg.upfront_rate, ctx);
                Track {
                    path: path.to_path_buf(),
                    name,
                    stream: stream.clone(),
                    progress: Some(src.progress.clone()),
                    source: src,
                    on_demand: None,
                }
            }
            DecodeMode::OnDemand => {
                let src = OnDemandSource::new(tools, path, stream, ctx);
                Track {
                    path: path.to_path_buf(),
                    name,
                    stream: stream.clone(),
                    progress: None,
                    source: src.clone(),
                    on_demand: Some(src),
                }
            }
        })
    }

    fn load_track(&mut self, slot: usize, path: PathBuf, stream: AudioStream) {
        let ctx = self.ctx_handle();
        let Some(track) = self.make_source(&path, &stream, &ctx) else { return };
        if let Some(old) = self.tracks[slot].take() {
            self.cache.forget_source(old.source.id());
        }
        if slot == 1 {
            self.offset = 0.0;
        }
        if self.tracks.iter().all(Option::is_none) {
            self.pos = 0.0;
            self.start_view = true;
        }
        self.info(format!("Opened {} ({})", track.name, track.stream.describe()));
        self.tracks[slot] = Some(track);
    }

    fn ctx_handle(&self) -> egui::Context {
        self.ctx.clone()
    }

    fn set_decode(&mut self, mode: DecodeMode, rate: u32) {
        let reopen = self.cfg.decode_mode != mode || (mode == DecodeMode::Upfront && self.cfg.upfront_rate != rate);
        let rate_changed = self.cfg.upfront_rate != rate;
        self.cfg.decode_mode = mode;
        self.cfg.upfront_rate = rate;
        if mode == DecodeMode::Upfront && (reopen || rate_changed) {
            self.cfg.max_frequency = rate / 2;
        }
        if !reopen {
            return;
        }
        let ctx = self.ctx_handle();
        for slot in 0..2 {
            if let Some(old) = self.tracks[slot].take() {
                self.cache.forget_source(old.source.id());
                self.tracks[slot] = self.make_source(&old.path, &old.stream, &ctx);
            }
        }
        self.last_key = None;
    }

    /// Restores every setting except the ffmpeg path, last folder and window size.
    fn reset_to_defaults(&mut self) {
        let d = Config::default();
        self.set_decode(d.decode_mode, d.upfront_rate);
        let keep = (
            std::mem::take(&mut self.cfg.ffmpeg_path),
            std::mem::take(&mut self.cfg.last_dir),
            self.cfg.window_width,
            self.cfg.window_height,
        );
        self.cfg = Config {
            ffmpeg_path: keep.0,
            last_dir: keep.1,
            window_width: keep.2,
            window_height: keep.3,
            ..d
        };
        self.update_ratio();
        self.info("Settings reset to defaults");
    }

    fn close_all(&mut self) {
        for t in self.tracks.iter_mut() {
            if let Some(old) = t.take() {
                self.cache.forget_source(old.source.id());
            }
        }
        self.texture = None;
        self.last_key = None;
        self.pos = 0.0;
        self.start_view = true;
        self.offset = 0.0;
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
        self.info(format!("Removed {removed} cached files ({:.1} MB)", freed as f64 / 1e6));
    }

    // ---------------------------------------------------------------- search

    fn start_search(&mut self, kind: SearchStep) {
        if self.searching.is_some() {
            return;
        }
        if self.tracks.iter().any(Option::is_none) {
            self.error("Open two tracks to search for the delay.");
            return;
        }
        let step = match kind {
            SearchStep::View => self.step(),
            SearchStep::Millisecond => 0.001,
            SearchStep::Sample => 1.0 / self.tracks[0].as_ref().map_or(48000, |t| t.source.rate()) as f64,
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        let cache = self.cache.clone();
        let tracks = self.sources();
        let view = self.view();
        let ctx = self.ctx_handle();
        std::thread::spawn(move || {
            let _ = tx.send(search::run(&cache, &tracks, &view, step));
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
                    self.offset += delta;
                    self.info(format!("Search moved the second track by {:+.3} ms", -delta * 1000.0));
                }
                Err(e) => self.error(e),
            }
        }
    }

    fn poll_changelog(&mut self) {
        if let ChangelogState::Loading(rx) = &self.changelog {
            match rx.try_recv() {
                Ok(Ok(text)) => self.changelog = ChangelogState::Loaded(text),
                Ok(Err(e)) => self.changelog = ChangelogState::Failed(e),
                Err(crossbeam_channel::TryRecvError::Empty) => {}
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.changelog = ChangelogState::Failed("fetch thread ended unexpectedly".to_owned());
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
            Err(crossbeam_channel::TryRecvError::Disconnected) => Err("update thread ended unexpectedly".to_owned()),
        };
        match result {
            Ok(path) => {
                // Save first so the new process reads the current settings.
                self.save_config(ctx, true);
                update::relaunch(&path);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                self.update = UpdateState::Idle;
            }
            Err(_) if cancelled => self.update = UpdateState::Idle,
            Err(e) => self.update = UpdateState::Failed(e),
        }
    }

    fn start_update(&mut self, target: update::Target) {
        let Some(version) = (match &self.changelog {
            ChangelogState::Loaded(t) => newer_version(t),
            _ => None,
        }) else {
            return;
        };
        let progress = update::Progress::new();
        let rx = update::start(target, version.clone(), progress.clone(), self.ctx_handle());
        self.update = UpdateState::Running { progress, version, rx };
    }

    fn start_changelog_fetch(&mut self) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = self.ctx_handle();
        std::thread::spawn(move || {
            let _ = tx.send(fetch_changelog());
            ctx.request_repaint();
        });
        self.changelog = ChangelogState::Loading(rx);
    }

    /// Applies a changed UI scale or font choice (also after "Reset to defaults").
    fn apply_view(&mut self, ctx: &egui::Context) {
        if self.applied_scale != self.cfg.ui_scale {
            ctx.set_zoom_factor(self.cfg.ui_scale as f32 / 100.0);
            self.applied_scale = self.cfg.ui_scale;
        }
        if self.applied_font != self.cfg.font {
            self.applied_font = self.cfg.font;
            if let Some(problem) = icons::install_fonts(ctx, self.cfg.font) {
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

    /// Uses the ffmpeg in `dir` if it and ffprobe really are there; otherwise changes nothing.
    fn choose_ffmpeg_dir(&mut self, ctx: &egui::Context, dir: PathBuf) {
        let found = ffmpeg::locate(&dir.to_string_lossy()).filter(|t| t.ffmpeg.parent() == Some(dir.as_path()));
        match found {
            Some(tools) => {
                self.cfg.ffmpeg_path = dir.to_string_lossy().into_owned();
                self.tools = Some(tools);
                self.save_config(ctx, true);
                self.info(format!("Using ffmpeg from {}", dir.display()));
            }
            None => self.error(format!("No working ffmpeg and ffprobe in {}", dir.display())),
        }
    }

    fn save_config(&mut self, ctx: &egui::Context, force: bool) {
        if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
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
                    self.error(format!("Cannot save config.toml: {e}"));
                }
            }
            self.saved_cfg = self.cfg.clone();
            self.last_save = Instant::now();
        }
    }
}


impl eframe::App for PitchApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        icons::set_icon_colors(self.cfg.icon_colors);
        let ctx = ui.ctx().clone();
        self.apply_theme(&ctx);
        self.apply_view(&ctx);
        self.poll_search();
        self.poll_changelog();
        self.poll_update(&ctx);
        self.handle_dropped_files(&ctx);
        self.handle_keys(&ctx);

        egui::Panel::top("menu").show(ui, |ui| {
            self.menu_bar(ui);
        });
        let toolbar_frame = egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(8, 4));
        egui::Panel::top("toolbar").frame(toolbar_frame).resizable(false).show(ui, |ui| {
            self.toolbar(ui);
        });
        egui::Panel::bottom("message").exact_size(26.0).show(ui, |ui| self.message_bar(ui));
        egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
            self.canvas(ui);
        });
        self.windows(&ctx);
        self.save_config(&ctx, false);
        #[cfg(debug_assertions)]
        self.debug_screenshot(&ctx);
    }

    fn on_exit(&mut self) {
        let ctx = self.ctx.clone();
        self.save_config(&ctx, true);
    }
}
