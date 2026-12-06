use crate::config::{ColorScheme, Config, DecodeMode, Envelope, FontChoice, StretchMode, Theme};
use crate::ffmpeg::{self, AudioStream, Tools};
use crate::icons::{self, icon};
use crate::render::{self, Renderer, Request, View};
use crate::search;
use crate::source::{self, OnDemandSource, PcmSource, Progress, SampleSource};
use crate::spectrum::ColumnCache;
use crate::update;
use crate::fps;
use crossbeam_channel::Receiver;
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Key, Layout, Pos2, Rect, RichText, Sense, Stroke,
    TextureHandle, TextureOptions, Vec2, WidgetText, text::LayoutJob,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
enum SearchStep {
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

fn changelog_raw_url() -> String {
    let repo = env!("CARGO_PKG_REPOSITORY");
    let path = repo.strip_prefix("https://github.com/").unwrap_or(repo);
    format!("https://raw.githubusercontent.com/{path}/main/changelog.md")
}

fn changelog_page_url() -> String {
    format!("{}/blob/main/changelog.md", env!("CARGO_PKG_REPOSITORY"))
}

fn releases_url() -> String {
    format!("{}/releases/latest", env!("CARGO_PKG_REPOSITORY"))
}

fn parse_version(s: &str) -> Option<[u64; 3]> {
    let mut it = s.trim().trim_start_matches('v').split('.');
    let mut v = [0u64; 3];
    for slot in &mut v {
        *slot = it.next()?.parse().ok()?;
    }
    if it.next().is_some() { None } else { Some(v) }
}

/// Version in a changelog heading like `# pitchcompare 0.2.0 - 2026.12.06.:`.
fn heading_version(line: &str) -> Option<[u64; 3]> {
    let h = line.strip_prefix("# ")?;
    parse_version(h.split_whitespace().nth(1)?)
}

/// The newest version listed in the changelog if it is newer than this build.
fn newer_version(text: &str) -> Option<String> {
    let current = parse_version(env!("CARGO_PKG_VERSION"))?;
    let (v, line) = text.lines().find_map(|l| heading_version(l).map(|v| (v, l)))?;
    if v <= current {
        return None;
    }
    line.strip_prefix("# ")?.split_whitespace().nth(1).map(str::to_owned)
}

/// The changelog sections newer than this build.
fn changelog_since_current(text: &str) -> String {
    let current = parse_version(env!("CARGO_PKG_VERSION")).unwrap_or([0; 3]);
    let mut out = String::new();
    let mut keep = false;
    for line in text.lines() {
        if line.starts_with("# ") {
            keep = heading_version(line).is_some_and(|v| v > current);
        }
        if keep {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn fetch_changelog() -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .user_agent(concat!("pitchcompare/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .build()
        .into();
    let mut resp = agent.get(&changelog_raw_url()).call().map_err(|e| e.to_string())?;
    let status = resp.status();
    if status.as_u16() != 200 {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    resp.body_mut().read_to_string().map_err(|e| e.to_string())
}

/// Fonts and the ready-made format for `code` spans in the changelog.
struct CodeStyle {
    body: egui::FontId,
    mono: egui::FontId,
    /// Line height that puts the code baseline on the body baseline, if one exists.
    line_height: Option<f32>,
}

impl CodeStyle {
    fn new(ui: &egui::Ui, font: FontChoice) -> Self {
        let body = egui::TextStyle::Body.resolve(ui.style());
        let mut mono = egui::TextStyle::Monospace.resolve(ui.style());
        // Hack (monospace) looks bigger than Ubuntu-Light at the same size, so shrink it.
        // The system fonts already have matching x-heights. For the bundled pairs the factor is
        // x-height(sans) / x-height(mono), from OS/2 sxHeight / unitsPerEm: Fira 0.527/0.5265,
        // Plex 0.516/0.516, Inter 0.5459/JetBrains 0.55, Geist 0.53/0.53.
        mono.size = body.size
            * match font {
                FontChoice::Egui => 0.9,
                FontChoice::System => 1.0,
                FontChoice::Fira => 1.0,
                FontChoice::Plex => 1.0,
                FontChoice::InterJetBrains => 0.99,
                FontChoice::Geist => 1.0,
            };
        // Ascent (baseline offset in a row) and row height of a font.
        let measure = |f: &mut egui::epaint::text::FontsView<'_>, id: &egui::FontId| {
            let galley = f.layout_no_wrap("x".to_owned(), id.clone(), Color32::WHITE);
            let asc = galley.rows.first().and_then(|r| r.row.glyphs.first()).map_or(0.0, |g| g.pos.y);
            (asc, f.row_height(id))
        };
        let ((asc_b, h_b), (asc_m, h_m)) = ui.ctx().fonts_mut(|f| (measure(f, &body), measure(f, &mono)));
        // With valign BOTTOM the line boxes are aligned at the bottom; this line height
        // makes the baselines coincide.
        let l = 2.0 * (asc_m - asc_b + h_b) - h_m;
        let line_height = (l > 0.0 && l <= h_b).then_some(l);
        Self { body, mono, line_height }
    }
}

/// Builds one wrapping layout job for a line, with `code` spans in monospace.
fn markdown_line(text: &str, ui: &egui::Ui, style: &CodeStyle) -> LayoutJob {
    let color = ui.visuals().text_color();
    let mut job = LayoutJob::default();
    for (i, part) in text.split('`').enumerate() {
        if part.is_empty() {
            continue;
        }
        let code = i % 2 == 1;
        let (font, col) = if code { (style.mono.clone(), icons::AMBER) } else { (style.body.clone(), color) };
        let mut format = egui::TextFormat::simple(font, col);
        format.valign = egui::Align::BOTTOM;
        if code {
            format.line_height = style.line_height;
        }
        job.append(part, 0.0, format);
    }
    job
}

/// Heading `<name> <version> - <date>` as one coloured strong layout job, or None if it does not match.
fn heading_job(text: &str, ui: &egui::Ui) -> Option<LayoutJob> {
    let (left, date) = text.split_once(" - ")?;
    let (name, version) = left.trim().split_once(' ')?;
    let (name, version, date) = (name.trim(), version.trim(), date.trim());
    if name.is_empty() || version.is_empty() || date.is_empty() {
        return None;
    }
    let mut font = egui::TextStyle::Heading.resolve(ui.style());
    font.size = 16.0;
    let mut job = LayoutJob::default();
    for (part, col) in [
        (name, icons::ORANGE),
        (" ", ui.visuals().strong_text_color()),
        (version, icons::SKY),
        (" - ", ui.visuals().strong_text_color()),
        (date, icons::VIOLET),
    ] {
        job.append(part, 0.0, egui::TextFormat::simple(font.clone(), col));
    }
    Some(job)
}

/// Minimal markdown rendering for the changelog: headings, bullets, nested bullets, code spans.
fn changelog_ui(ui: &mut egui::Ui, text: &str, font: FontChoice) {
    let style = CodeStyle::new(ui, font);
    let mut first_heading = true;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(h) = line.strip_prefix("# ") {
            if !first_heading {
                ui.add_space(12.0);
            }
            first_heading = false;
            let h = h.trim_end().trim_end_matches(':');
            match heading_job(h, ui) {
                Some(job) => ui.label(job),
                None => ui.label(RichText::new(h).size(16.0).strong()),
            };
            ui.add_space(4.0);
            continue;
        }
        let (indent, text) = if let Some(t) = line.strip_prefix("  - ") {
            (18.0, t)
        } else if let Some(t) = line.strip_prefix("- ") {
            (0.0, t)
        } else {
            (0.0, line)
        };
        let is_bullet = text.len() != line.len() || line.starts_with("- ");
        ui.horizontal_top(|ui| {
            ui.add_space(indent + 4.0);
            if is_bullet {
                ui.label("\u{2022}");
            }
            ui.add(egui::Label::new(markdown_line(text, ui, &style)).wrap());
        });
    }
}

fn rich(glyph: &str, color: Color32, text: &str, ui: &egui::Ui) -> WidgetText {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let mut job = LayoutJob::default();
    job.append(glyph, 0.0, egui::TextFormat::simple(font.clone(), icons::icon_color(color, ui.visuals().text_color())));
    job.append(&format!("  {text}"), 0.0, egui::TextFormat::simple(font, ui.visuals().text_color()));
    job.into()
}

fn rich_after(text: &str, glyph: &str, color: Color32, ui: &egui::Ui) -> WidgetText {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let mut job = LayoutJob::default();
    job.append(text, 0.0, egui::TextFormat::simple(font.clone(), ui.visuals().text_color()));
    job.append(glyph, 3.0, egui::TextFormat::simple(font, icons::icon_color(color, ui.visuals().text_color())));
    job.into()
}

pub fn format_time(t: f64, millis: bool) -> String {
    let sign = if t < 0.0 { "-" } else { "" };
    let t = t.abs();
    let total_ms = (t * 1000.0).round() as u64;
    let (h, m, s, ms) = (total_ms / 3_600_000, total_ms / 60_000 % 60, total_ms / 1000 % 60, total_ms % 1000);
    if millis {
        format!("{sign}{h}:{m:02}:{s:02}.{ms:03}")
    } else {
        format!("{sign}{h}:{m:02}:{s:02}")
    }
}

fn format_freq(f: f64) -> String {
    if f >= 1000.0 {
        let k = f / 1000.0;
        if (k - k.round()).abs() < 1e-6 { format!("{}k", k.round()) } else { format!("{}k", trim_num(k)) }
    } else {
        format!("{f:.0}")
    }
}

fn format_range(a: f64, b: f64) -> String {
    if b >= 1000.0 {
        format!("{} \u{2013} {} kHz", trim_num(a / 1000.0), trim_num(b / 1000.0))
    } else {
        format!("{a:.0} \u{2013} {b:.0} Hz")
    }
}

/// Visible fraction of the frequency axis at a vertical zoom step.
fn freq_span(zoom: i32) -> f64 {
    2f64.powf(-(zoom.clamp(0, 10) as f64) / 2.0)
}

/// Visible window [u_lo, u_hi] of the frequency axis.
fn freq_window(zoom: i32, scroll: f64) -> (f64, f64) {
    let span = freq_span(zoom);
    let lo = scroll.clamp(0.0, 1.0) * (1.0 - span);
    (lo, lo + span)
}

/// The scrollbar thumb inside `track`; with low frequencies at the bottom the window at the low end is at the bottom.
fn freq_thumb(track: Rect, zoom: i32, scroll: f64, low_at_top: bool) -> Rect {
    let h = ((track.height() as f64 * freq_span(zoom)) as f32).max(12.0).min(track.height());
    let travel = track.height() - h;
    let f = scroll.clamp(0.0, 1.0) as f32;
    let off = if low_at_top { f * travel } else { (1.0 - f) * travel };
    Rect::from_min_size(Pos2::new(track.left(), track.top() + off), Vec2::new(track.width(), h))
}

fn freq_scroll_from_offset(off: f32, travel: f32, low_at_top: bool) -> f64 {
    let t = (off / travel).clamp(0.0, 1.0) as f64;
    if low_at_top { t } else { 1.0 - t }
}

/// A "nice" step (1, 2 or 5 times a power of ten) that is at least `target`.
fn nice_step(target: f64) -> f64 {
    let target = target.max(1e-9);
    let base = 10f64.powf(target.log10().floor());
    [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * base).find(|s| *s >= target * 0.9999).unwrap_or(10.0 * base)
}

/// Rounded box behind the track labels and the decoding indicator.
fn paint_label_box(painter: &egui::Painter, rect: Rect, light: bool) {
    let bg = if light { Color32::from_white_alpha(215) } else { Color32::from_black_alpha(170) };
    painter.rect_filled(rect, 5.0, bg);
    if light {
        painter.rect_stroke(rect, 5.0, Stroke::new(1.0, Color32::from_black_alpha(40)), egui::StrokeKind::Inside);
    }
}

fn step_seconds(zoom: i32) -> f64 {
    0.010 * 2f64.powi(-zoom)
}

fn format_step(step: f64) -> String {
    if step >= 1.0 {
        format!("{step:.2} s/px")
    } else if step >= 0.001 {
        format!("{} ms/px", trim_num(step * 1000.0))
    } else {
        format!("{} µs/px", trim_num(step * 1e6))
    }
}

fn trim_num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl PitchApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let cfg = Config::load();
        let font_problem = icons::install_fonts(&cc.egui_ctx, cfg.font);
        cc.egui_ctx.set_zoom_factor(cfg.ui_scale as f32 / 100.0);
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let tools = ffmpeg::locate(&cfg.ffmpeg_path);
        let cache = Arc::new(ColumnCache::default());
        let logo = image::load_from_memory(include_bytes!("../assets/icon-256.png")).ok().map(|img| {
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

    fn view(&self) -> View {
        let (u_lo, u_hi) = freq_window(self.cfg.freq_zoom, self.cfg.freq_scroll);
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
            scheme: self.cfg.color_scheme,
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

    // ---------------------------------------------------------------- input

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.picker.is_some() {
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        let st = self.step();
        let len = self.timeline_len();
        for ev in events {
            let egui::Event::Key { key, physical_key, pressed: true, modifiers, .. } = ev else { continue };
            let is = |k: Key| key == k || physical_key == Some(k);
            let shift = modifiers.shift;
            if modifiers.alt {
                if let Some(p) = physical_key {
                    if p != Key::OpenBracket && p != Key::CloseBracket {
                        let open = match key {
                            Key::OpenBracket | Key::OpenCurlyBracket => Some(true),
                            Key::CloseBracket | Key::CloseCurlyBracket => Some(false),
                            _ => None,
                        };
                        if let Some(open) = open {
                            self.bracket_keys.retain(|(k, _)| *k != p);
                            self.bracket_keys.push((p, open));
                        }
                    }
                }
            }
            let altgr_bracket: Option<bool> = if shift && modifiers.alt {
                physical_key.and_then(|p| self.bracket_keys.iter().find(|(k, _)| *k == p).map(|&(_, open)| open))
            } else {
                None
            };
            let ctrl = modifiers.ctrl || modifiers.command;
            let digit = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9]
                .iter()
                .position(|k| is(*k));
            if ctrl && is(Key::O) {
                self.open_dialog(if shift { 1 } else { 0 });
            } else if is(Key::ArrowLeft) {
                if shift { self.offset += st } else { self.pos += st }
            } else if is(Key::ArrowRight) {
                if shift { self.offset -= st } else { self.pos -= st }
            } else if is(Key::ArrowUp) {
                if shift { self.offset -= 10.0 * st } else { self.pos -= 10.0 * st }
            } else if is(Key::ArrowDown) {
                if shift { self.offset += 10.0 * st } else { self.pos += 10.0 * st }
            } else if is(Key::PageUp) {
                if shift { self.offset -= 100.0 * st } else { self.pos -= 100.0 * st }
            } else if is(Key::PageDown) {
                if shift { self.offset += 100.0 * st } else { self.pos += 100.0 * st }
            } else if is(Key::OpenBracket) || key == Key::OpenCurlyBracket || altgr_bracket == Some(true) {
                if shift { self.offset -= 1000.0 * st } else { self.pos -= 1000.0 * st }
            } else if is(Key::CloseBracket) || key == Key::CloseCurlyBracket || altgr_bracket == Some(false) {
                if shift { self.offset += 1000.0 * st } else { self.pos += 1000.0 * st }
            } else if is(Key::Home) {
                self.pos = 0.0;
                self.start_view = true;
            } else if is(Key::End) {
                self.pos = len.unwrap_or(self.pos);
            } else if is(Key::Num0) {
                if shift { self.offset = 0.0 } else { self.pos = len.unwrap_or(self.pos) }
            } else if let Some(d) = digit {
                if let Some(len) = len {
                    self.pos = len * 0.1 * (d + 1) as f64;
                }
            } else if is(Key::Plus) || is(Key::Equals) {
                if ctrl { self.brighter() } else { self.key_zoom(ctx, 1) }
            } else if is(Key::Minus) {
                if ctrl { self.darker() } else { self.key_zoom(ctx, -1) }
            } else if is(Key::R) && !ctrl {
                self.cfg.stretch_mode = self.cfg.stretch_mode.next();
            } else if is(Key::S) {
                self.start_search(if ctrl { SearchStep::Sample } else if shift { SearchStep::Millisecond } else { SearchStep::View });
            } else if is(Key::E) && !ctrl {
                self.cfg.envelope = self.cfg.envelope.next();
            } else if is(Key::F1) {
                self.show_shortcuts = !self.show_shortcuts;
            }
        }
        self.clamp_pos();
    }

    fn brighter(&mut self) {
        self.cfg.brightness = (self.cfg.brightness * 1.5).min(4000.0);
    }

    fn darker(&mut self) {
        self.cfg.brightness = (self.cfg.brightness / 1.5).max(1.0);
    }

    /// Vertical zoom by `by` steps, keeping the centre of the visible window fixed.
    fn freq_zoom(&mut self, by: i32) {
        let (lo, hi) = freq_window(self.cfg.freq_zoom, self.cfg.freq_scroll);
        let centre = (lo + hi) / 2.0;
        self.cfg.freq_zoom = (self.cfg.freq_zoom + by).clamp(0, 10);
        let span = freq_span(self.cfg.freq_zoom);
        self.cfg.freq_scroll = if span < 1.0 {
            ((centre - span / 2.0).clamp(0.0, 1.0 - span) / (1.0 - span)).clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    fn key_zoom(&mut self, ctx: &egui::Context, by: i32) {
        let ppp = ctx.pixels_per_point();
        let hit = self.last_area.and_then(|(area, cols)| {
            let p = ctx.input(|i| i.pointer.latest_pos())?;
            area.contains(p).then_some((((p.x - area.left()) * ppp) as f64, cols))
        });
        match hit {
            Some((col, cols)) => self.zoom_at(by, Some(col), cols),
            None => self.zoom(by),
        }
    }

    fn zoom(&mut self, by: i32) {
        self.cfg.zoom = (self.cfg.zoom + by).clamp(-8, 8);
    }

    /// Zoom so that the time under column `anchor_col` stays under it
    /// (same mapping as `View::column_time`). No anchor means the centre.
    fn zoom_at(&mut self, by: i32, anchor_col: Option<f64>, cols: usize) {
        let old = self.cfg.zoom;
        let old_step = self.step();
        self.zoom(by);
        if let Some(col) = anchor_col {
            if self.cfg.zoom != old {
                let half = (cols / 2) as f64;
                let t = self.pos + (col - half) * old_step;
                self.pos = t - (col - half) * self.step();
                self.clamp_pos();
            }
        }
    }

    // ---------------------------------------------------------------- menu bar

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

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (tc1, tc2) = self.cfg.color_scheme.track_colors(!ui.visuals().dark_mode);
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button((icon(icons::FOLDER_OPEN, icons::AMBER), "File"), |ui| {
                if ui.button(rich(icons::FILE_MUSIC, tc1, "Open original...    Ctrl+O", ui)).clicked() {
                    ui.close();
                    self.open_dialog(0);
                }
                if ui.button(rich(icons::FILE_MUSIC, tc2, "Open second...    Ctrl+Shift+O", ui)).clicked() {
                    ui.close();
                    self.open_dialog(1);
                }
                ui.separator();
                let both = self.tracks.iter().all(Option::is_some);
                if ui.add_enabled(both, egui::Button::new(rich(icons::SHUFFLE, icons::VIOLET, "Swap tracks", ui))).clicked() {
                    self.tracks.swap(0, 1);
                    self.offset = 0.0;
                    ui.close();
                }
                let any = self.tracks.iter().any(Option::is_some);
                if ui.add_enabled(any, egui::Button::new(rich(icons::FILE_X, icons::ROSE, "Close tracks", ui))).clicked() {
                    self.close_all();
                    ui.close();
                }
                ui.separator();
                if ui.button(rich(icons::LOG_OUT, icons::SLATE, "Quit", ui)).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });

            ui.menu_button((icon(icons::SLIDERS, icons::VIOLET), "View"), |ui| {
                ui.menu_button(rich(icons::PALETTE, icons::PINK, "Theme", ui), |ui| {
                    ui.radio_value(&mut self.cfg.theme, Theme::System, rich(icons::MONITOR, icons::SKY, "System", ui));
                    ui.radio_value(&mut self.cfg.theme, Theme::Dark, rich(icons::MOON, icons::INDIGO, "Dark", ui));
                    ui.radio_value(&mut self.cfg.theme, Theme::Light, rich(icons::SUN, icons::AMBER, "Light", ui));
                });
                ui.menu_button(rich(icons::PALETTE, icons::PINK, "Comparison colors", ui), |ui| {
                    let light = !ui.visuals().dark_mode;
                    for (scheme, text) in [
                        (ColorScheme::HdaudioTools, "hdaudio-tools: red / green, yellow where equal"),
                        (ColorScheme::Pitchcompare, "pitchcompare: orange / blue, neutral where equal"),
                    ] {
                        let (c1, c2) = scheme.track_colors(light);
                        let font = egui::TextStyle::Button.resolve(ui.style());
                        let mut job = LayoutJob::default();
                        job.append("\u{25A0}", 0.0, egui::TextFormat::simple(font.clone(), c1));
                        job.append("\u{25A0}", 0.0, egui::TextFormat::simple(font.clone(), c2));
                        job.append(&format!("  {text}"), 0.0, egui::TextFormat::simple(font, ui.visuals().text_color()));
                        ui.radio_value(&mut self.cfg.color_scheme, scheme, job);
                    }
                });
                ui.menu_button(rich(icons::ZOOM_IN, icons::SKY, "Scaling", ui), |ui| {
                    for pct in (80..=150).step_by(10) {
                        ui.radio_value(&mut self.cfg.ui_scale, pct, format!("{pct}%"));
                    }
                });
                ui.menu_button(rich(icons::TYPE, icons::TEAL, "Font", ui), |ui| {
                    for font in FontChoice::ALL {
                        ui.radio_value(&mut self.cfg.font, font, font.label());
                    }
                });
                ui.checkbox(&mut self.cfg.icon_colors, rich(icons::PAINTBRUSH, icons::PINK, "Icon colors", ui));
                ui.menu_button(rich(icons::CHART_COLUMN, icons::GREEN, "Level meter (E)", ui), |ui| {
                    for e in [Envelope::Rms, Envelope::Peak, Envelope::Off] {
                        ui.radio_value(&mut self.cfg.envelope, e, e.label());
                    }
                });
                ui.menu_button(rich(icons::WAVES, icons::CYAN, "Frequency axis", ui), |ui| {
                    ui.radio_value(&mut self.cfg.log_frequency, false, "Linear");
                    ui.radio_value(&mut self.cfg.log_frequency, true, "Logarithmic");
                    ui.separator();
                    for f in [4000u32, 6000, 8000, 12000, 16000, 24000] {
                        ui.radio_value(&mut self.cfg.max_frequency, f, format!("Up to {} kHz", f / 1000));
                    }
                    let rate = self.cfg.upfront_rate;
                    if self.cfg.decode_mode == DecodeMode::Upfront && self.cfg.max_frequency > rate / 2 {
                        ui.label(RichText::new(format!("The {} kHz mixdown stops at {} kHz.", rate / 1000, rate / 2000)).small().weak());
                    }
                });
                ui.menu_button(rich(icons::TIMER, icons::TEAL, "FFT window", ui), |ui| {
                    for ms in [21.0f32, 32.0, 43.0, 64.0, 85.0, 128.0] {
                        ui.radio_value(&mut self.cfg.fft_window_ms, ms, format!("{ms:.0} ms"));
                    }
                    ui.label(RichText::new("Longer windows separate close frequencies better.").small().weak());
                });
                ui.menu_button(rich(icons::SCALING, icons::LIME, "Layout", ui), |ui| {
                    ui.checkbox(&mut self.cfg.low_frequencies_at_top, "Flip spectrogram")
                        .on_hover_text("Draw low frequencies at the top, like compare2");
                    ui.checkbox(&mut self.cfg.meter_grows_down, "Flip level meter")
                        .on_hover_text("Level meter bars grow downward from the top (off is the compare2 default: upward from the bottom)");
                    ui.checkbox(&mut self.cfg.meter_on_top, "Level meter above spectrogram")
                        .on_hover_text("Off is the compare2 default: meter below the spectrogram");
                });
                ui.checkbox(&mut self.cfg.show_position_line, rich(icons::RULER, icons::CYAN, "Position line", ui))
                    .on_hover_text("The position shown in the toolbar is at this line");
                ui.checkbox(&mut self.cfg.show_search_range, rich(icons::SCAN_SEARCH, icons::VIOLET, "Search range lines", ui))
                    .on_hover_text("The S key searches for the delay between these lines");
                ui.separator();
                if ui.button(rich(icons::ROTATE_CCW, icons::ORANGE, "Reset delay    Shift+0", ui)).clicked() {
                    self.offset = 0.0;
                }
                ui.separator();
                if ui.button(rich(icons::ROTATE_CCW, icons::ORANGE, "Reset to defaults", ui)).clicked() {
                    self.reset_to_defaults();
                    ui.close();
                }
            });

            ui.menu_button((icon(icons::HARD_DRIVE, icons::TEAL), "Decoding"), |ui| {
                let (mut mode, mut rate) = (self.cfg.decode_mode, self.cfg.upfront_rate);
                for r in [16_000u32, 32_000, 48_000] {
                    let selected = mode == DecodeMode::Upfront && rate == r;
                    let mb = 2.0 * r as f64 * 3600.0 / 1e6;
                    let text = rich(icons::ZAP, icons::AMBER, &format!("Upfront: {} kHz mono", r / 1000), ui);
                    let resp = ui.radio(selected, text).on_hover_text(format!(
                        "Decodes the whole file once, cached in temp. Seeking is then instant and exact. Uses about {mb:.0} MB of memory per hour of audio. Choosing it also sets the frequency axis to 0-{} kHz.", r / 2000
                    ));
                    if resp.clicked() {
                        mode = DecodeMode::Upfront;
                        rate = r;
                    }
                }
                if ui
                    .radio(mode == DecodeMode::OnDemand, rich(icons::AUDIO_LINES, icons::SKY, "On demand: full rate, ffmpeg seeks", ui))
                    .on_hover_text("Decodes only what is on screen. Starts at once, but seeking in raw streams can be slightly off.")
                    .clicked()
                {
                    mode = DecodeMode::OnDemand;
                }
                if mode != self.cfg.decode_mode || rate != self.cfg.upfront_rate {
                    self.set_decode(mode, rate);
                    ui.close();
                }
                ui.separator();
                if ui.button(rich(icons::TRASH, icons::ROSE, "Clear cache folder", ui)).clicked() {
                    self.clear_cache();
                    ui.close();
                }
                ui.label(RichText::new(source::cache_dir().display().to_string()).small().weak());
                ui.separator();
                if ui.button(rich(icons::FOLDER_OPEN, icons::LIME, "ffmpeg folder…", ui)).clicked() {
                    let mut dialog = rfd::FileDialog::new();
                    let current = Path::new(self.cfg.ffmpeg_path.trim());
                    if !self.cfg.ffmpeg_path.trim().is_empty() && current.is_dir() {
                        dialog = dialog.set_directory(current);
                    }
                    if let Some(dir) = dialog.pick_folder() {
                        self.choose_ffmpeg_dir(&ctx, dir);
                    }
                    ui.close();
                }
                let auto = ui.add_enabled(
                    !self.cfg.ffmpeg_path.is_empty(),
                    egui::Button::new(rich(icons::ROTATE_CCW, icons::CYAN, "Find ffmpeg automatically", ui)),
                );
                if auto.clicked() {
                    self.cfg.ffmpeg_path.clear();
                    self.tools = ffmpeg::locate("");
                    match self.tools.as_ref().and_then(|t| t.ffmpeg.parent()).map(|d| d.display().to_string()) {
                        Some(d) => self.info(format!("Using ffmpeg from {d}")),
                        None => self.error("ffmpeg and ffprobe were not found"),
                    }
                    self.save_config(&ctx, true);
                    ui.close();
                }
                let in_use = self.tools.as_ref().map_or("ffmpeg: not found".to_owned(), |t| t.ffmpeg.display().to_string());
                ui.label(RichText::new(in_use).small().weak());
            });

            ui.menu_button((icon(icons::CIRCLE_HELP, icons::BLUE), "Help"), |ui| {
                if ui.button(rich(icons::KEYBOARD, icons::VIOLET, "Keyboard shortcuts    F1", ui)).clicked() {
                    self.show_shortcuts = true;
                    ui.close();
                }
                if ui.button(rich(icons::SCROLL_TEXT, icons::AMBER, "Changelog", ui)).clicked() {
                    self.show_changelog = true;
                    if matches!(self.changelog, ChangelogState::Idle | ChangelogState::Failed(_)) {
                        self.start_changelog_fetch();
                    }
                    ui.close();
                }
                if ui.button(rich(icons::INFO, icons::SKY, "About pitchcompare", ui)).clicked() {
                    self.show_about = true;
                    ui.close();
                }
            });

            if let ChangelogState::Loaded(text) = &self.changelog {
                if let Some(v) = newer_version(text) {
                    let label = RichText::new(format!("New update available! ({v}) click here to update")).color(icons::AMBER);
                    if ui.button(label).clicked() {
                        self.show_update = true;
                    }
                }
            }
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let [stretch_w, status_w] = self.toolbar_widths;
        let fits = stretch_w + 16.0 + status_w <= ui.available_width();
        let h = ui.spacing().interact_size.y;
        let mut widths = [0.0_f32; 2];
        let measure_status = |ui: &mut egui::Ui, this: &mut Self| {
            this.status(ui);
            ui.min_rect().width()
        };
        if fits {
            ui.horizontal(|ui| {
                widths[0] = ui.horizontal(|ui| self.stretch_controls(ui)).response.rect.width();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    widths[1] = measure_status(ui, self);
                });
            });
        } else {
            ui.vertical(|ui| {
                widths[0] = ui.horizontal(|ui| self.stretch_controls(ui)).response.rect.width();
                ui.allocate_ui_with_layout(Vec2::new(status_w, h), Layout::right_to_left(Align::Center), |ui| {
                    widths[1] = measure_status(ui, self);
                });
            });
        }
        if (widths[0] - stretch_w).abs() > 0.5 || (widths[1] - status_w).abs() > 0.5 {
            self.toolbar_widths = widths;
            ui.ctx().request_repaint();
        }
    }

    fn stretch_controls(&mut self, ui: &mut egui::Ui) {
        // As tall as an fps editor (frame: 2 px inner margin + 1 px stroke on each side), so every item centres on one line.
        ui.set_min_height(ui.spacing().interact_size.y + 6.0);
        let (glyph, color) = match self.cfg.stretch_mode {
            StretchMode::Resample => (icons::GAUGE, icons::PINK),
            StretchMode::TimeStretch => (icons::TIMER, icons::SKY),
            StretchMode::Untouched => (icons::CIRCLE_X, icons::SLATE),
        };
        egui::ComboBox::from_id_salt("mode")
            .selected_text(rich(glyph, color, self.cfg.stretch_mode.label(), ui))
            .width(132.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.cfg.stretch_mode, StretchMode::Resample, rich(icons::GAUGE, icons::PINK, "Resample", ui));
                ui.selectable_value(&mut self.cfg.stretch_mode, StretchMode::TimeStretch, rich(icons::TIMER, icons::SKY, "Time-stretch", ui));
                ui.selectable_value(&mut self.cfg.stretch_mode, StretchMode::Untouched, rich(icons::CIRCLE_X, icons::SLATE, "Untouched", ui));
            })
            .response
            .on_hover_text("R cycles: resample, time-stretch, untouched");

        let changed_in = fps_editor(ui, "in", "from", &mut self.cfg.input_fps, "Frame rate the second track was made for");
        let font = egui::TextStyle::Button.resolve(ui.style());
        let arrow_color = icons::icon_color(icons::ORANGE, ui.visuals().text_color());
        // Lucide arrow-right drawn as lines (24x24 viewBox), so it is centred on the row with any font.
        let s = font.size * 1.05;
        let editor_h = ui.spacing().interact_size.y + 6.0;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(s, editor_h), Sense::hover());
        let k = s / 24.0;
        let c = rect.center();
        let pt = |x: f32, y: f32| c + egui::vec2((x - 12.0) * k, (y - 12.0) * k);
        let width = (2.0 * k).max(1.0);
        let stroke = egui::Stroke::new(width, arrow_color);
        let painter = ui.painter();
        painter.line_segment([pt(5.0, 12.0), pt(19.0, 12.0)], stroke);
        painter.line(vec![pt(12.0, 5.0), pt(19.0, 12.0), pt(12.0, 19.0)], stroke);
        for p in [pt(5.0, 12.0), pt(19.0, 12.0), pt(12.0, 5.0), pt(12.0, 19.0)] {
            painter.circle_filled(p, width / 2.0, arrow_color);
        }
        resp.on_hover_text("input fps -> output fps");
        let changed_out = fps_editor(ui, "out", "to", &mut self.cfg.output_fps, "Frame rate of the original");
        if changed_in || changed_out {
            self.update_ratio();
        }
        let valid = fps::parse(&self.cfg.input_fps).is_some() && fps::parse(&self.cfg.output_fps).is_some();
        let ratio_text = RichText::new(format!("x{:.6}", self.ratio)).text_style(egui::TextStyle::Button);
        ui.label(if valid { ratio_text } else { ratio_text.color(icons::RED) })
            .on_hover_text("Speed factor of the second track (output / input)");
        for text in [&self.cfg.input_fps, &self.cfg.output_fps] {
            if let Some(w) = fps::warning(text) {
                ui.label(RichText::new(format!("{}  {} is not NTSC", icons::TRIANGLE_ALERT, text.trim())).color(icons::ORANGE))
                    .on_hover_text(w);
            }
        }
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        // Right-to-left: the first item ends up rightmost.
        let font = egui::TextStyle::Button.resolve(ui.style());
        let color = ui.visuals().text_color();
        let h = ui.spacing().interact_size.y;
        // Fixed-width slot (widest expected text) with right-aligned text, so values do not jitter.
        let slot = |ui: &mut egui::Ui, widest: &str, text: String| -> egui::Response {
            let w = ui.painter().layout_no_wrap(widest.to_owned(), font.clone(), color).size().x.ceil();
            ui.allocate_ui_with_layout(Vec2::new(w, h), Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(text).text_style(egui::TextStyle::Button));
            })
            .response
        };
        slot(ui, "39.063 µs/px", format_step(self.step()));
        ui.label(icon(icons::RULER, icons::CYAN)).on_hover_text("Zoom (+ / -)");
        ui.add_space(6.0);
        let delay_ms = -self.offset * 1000.0;
        slot(ui, "+00000.000 ms", format!("{delay_ms:+.3} ms"))
            .on_hover_text("Delay of the second track, after stretching (Shift + arrows, S to search)");
        ui.label(icon(icons::ARROW_RIGHT_LEFT, icons::ORANGE));
        ui.add_space(6.0);
        slot(ui, "00:00:00.000", format_time(self.pos, true)).on_hover_text("Position at the centre line");
        ui.label(icon(icons::CLOCK, icons::TEAL));
    }

    // ---------------------------------------------------------------- canvas

    /// Start box shown over the empty canvas while no track is loaded.
    fn welcome(&mut self, ctx: &egui::Context, center: Pos2) {
        egui::Area::new(egui::Id::unique("welcome_box"))
            .order(egui::Order::Middle)
            .pivot(Align2::CENTER_CENTER)
            .fixed_pos(center)
            .show(ctx, |ui| {
                let style = ctx.global_style();
                let frame = egui::Frame::popup(&style).corner_radius(10.0).inner_margin(20.0);
                frame.show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.with_layout(Layout::top_down(Align::Center), |ui| {
                        if let Some(logo) = &self.logo {
                            ui.add(egui::Image::new((logo.id(), Vec2::splat(112.0))));
                        }
                        ui.add_space(10.0);
                        ui.label(RichText::new(format!("pitchcompare {VERSION}")).size(22.0).strong());
                        ui.label(RichText::new("Compare the pitch and speed of two audio tracks").weak());
                        ui.add_space(18.0);
                        let (tc1, tc2) = self.cfg.color_scheme.track_colors(!ui.visuals().dark_mode);
                        let bw = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
                        ui.horizontal(|ui| {
                            if ui.add_sized([bw, 34.0], egui::Button::new(rich(icons::FILE_MUSIC, tc1, "Open original", ui))).clicked() {
                                self.open_dialog(0);
                            }
                            if ui.add_sized([bw, 34.0], egui::Button::new(rich(icons::FILE_MUSIC, tc2, "Open second track", ui))).clicked() {
                                self.open_dialog(1);
                            }
                        });
                        ui.add_space(10.0);
                        ui.add(egui::Label::new(RichText::new("or drop files onto the window: the first one becomes the original").weak()).wrap());
                        if self.tools.is_none() {
                            ui.add_space(16.0);
                            ui.label(RichText::new(format!("{}  ffmpeg and ffprobe were not found", icons::TRIANGLE_ALERT)).color(icons::ORANGE));
                            ui.label(RichText::new("Put them next to pitchcompare, add them to PATH, or choose their folder in Decoding > ffmpeg folder…").small().weak());
                        }
                    });
                });
            });
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let full = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(full, Sense::click_and_drag());
        let painter = ui.painter_at(full);
        let visuals = ui.visuals().clone();

        let ppp = ctx.pixels_per_point();
        let gutter = 50.0;
        let ruler = 22.0;
        let min_pane = 80.0_f32;
        let min_rows = (min_pane * ppp).round() as usize;
        let (bar_h, bar_gap, bar_pad, margin) = (12.0, 4.0, 3.0, 12.0);
        let row_h = ui.spacing().interact_size.y;
        let controls_gap = ui.spacing().item_spacing.x * 2.0 + 6.0;
        let controls_avail = (full.right() - margin) - (full.left() + gutter);
        let controls_wrapped = self.controls_widths[0] + controls_gap + self.controls_widths[1] > controls_avail;
        let controls_h = if controls_wrapped { row_h * 2.0 + bar_gap } else { row_h };
        let area = Rect::from_min_max(
            Pos2::new(full.left() + gutter, full.top() + ruler),
            Pos2::new(
                (full.right() - margin).max(full.left() + gutter + 1.0),
                (full.bottom() - bar_h - bar_gap - controls_h - bar_gap - bar_pad).max(full.top() + ruler + 1.0),
            ),
        );
        let cols = ((area.width() * ppp).floor() as usize).max(1);
        self.last_area = Some((area, cols));
        if self.start_view {
            self.start_view = false;
            let lead = (cols as f64 * 0.05).round();
            self.pos = ((cols / 2) as f64 - lead).max(0.0) * self.step();
            self.clamp_pos();
        }
        let total_rows = (area.height() * ppp).floor().max(1.0) as usize;
        let has_meter = self.cfg.envelope != Envelope::Off;
        let meter_on_top = self.cfg.meter_on_top;
        let env_rows_for = |fraction: f32| -> usize {
            if has_meter {
                let rows = (total_rows as f32 * fraction).round() as usize;
                let hi = total_rows.saturating_sub(min_rows);
                let lo = min_rows.min(hi);
                rows.clamp(lo, hi)
            } else {
                0
            }
        };

        // Overview bar: the whole timeline, the visible part highlighted.
        let bar_rect = Rect::from_min_size(Pos2::new(area.left(), area.bottom() + bar_gap), Vec2::new(area.width(), bar_h));
        let row_rect = Rect::from_min_size(Pos2::new(area.left(), bar_rect.bottom() + bar_gap), Vec2::new(area.width(), controls_h));
        let timeline = self.timeline_len().filter(|l| *l > 0.0);
        let bar_resp = ui
            .interact(bar_rect, ui.scope_id().with("overview"), Sense::click_and_drag())
            .on_hover_text("Drag to scroll, click to jump");
        if let Some(len) = timeline {
            if bar_resp.dragged() {
                self.pos += bar_resp.drag_delta().x as f64 / bar_rect.width() as f64 * len;
                self.clamp_pos();
            } else if bar_resp.clicked() {
                if let Some(p) = bar_resp.interact_pointer_pos() {
                    self.pos = ((p.x - bar_rect.left()) / bar_rect.width()) as f64 * len;
                    self.clamp_pos();
                }
            }
        }

        // Divider between the spectrogram and the level meter.
        let mut divider_resp = None;
        if has_meter {
            let env_rows = env_rows_for(self.cfg.meter_fraction);
            let boundary = if meter_on_top {
                area.top() + env_rows as f32 / ppp
            } else {
                area.bottom() - env_rows as f32 / ppp
            };
            let handle = Rect::from_center_size(Pos2::new(area.center().x, boundary), Vec2::new(area.width(), 8.0)).intersect(area);
            let r = ui.interact(handle, ui.scope_id().with("divider"), Sense::drag());
            let r = r.on_hover_cursor(egui::CursorIcon::ResizeVertical);
            if r.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
                let dy = r.drag_delta().y / area.height().max(1.0);
                let f = if meter_on_top { self.cfg.meter_fraction + dy } else { self.cfg.meter_fraction - dy };
                let h = area.height().max(1.0);
                let lo = (min_pane / h).min(1.0);
                let hi = (1.0 - min_pane / h).min(0.6).max(lo);
                self.cfg.meter_fraction = f.clamp(lo, hi);
            }
            divider_resp = Some(r);
        }
        let divider_active = divider_resp.as_ref().is_some_and(|r| r.hovered() || r.dragged());
        let blocked = bar_resp.dragged() || divider_resp.as_ref().is_some_and(|r| r.dragged());

        let env_rows = env_rows_for(self.cfg.meter_fraction);
        let spec_rows = total_rows - env_rows;
        let size_of = |rows: usize| Vec2::new(cols as f32 / ppp, rows as f32 / ppp);
        let (spec_rect, env_rect) = if meter_on_top {
            let env = Rect::from_min_size(area.min, size_of(env_rows));
            (Rect::from_min_size(env.left_bottom(), size_of(spec_rows)), env)
        } else {
            let spec = Rect::from_min_size(area.min, size_of(spec_rows));
            (spec, Rect::from_min_size(spec.left_bottom(), size_of(env_rows)))
        };

        // Frequency scrollbar in the right margin, next to the spectrogram.
        let sb_rect = Rect::from_min_max(Pos2::new(area.right() + 2.0, spec_rect.top()), Pos2::new(area.right() + 10.0, spec_rect.bottom()));
        let sb_resp = ui
            .interact(sb_rect, ui.scope_id().with("freq_scroll"), Sense::click_and_drag())
            .on_hover_text("Drag to move the frequency range");
        {
            let low_top = self.cfg.low_frequencies_at_top;
            let thumb = freq_thumb(sb_rect, self.cfg.freq_zoom, self.cfg.freq_scroll, low_top);
            let travel = sb_rect.height() - thumb.height();
            if travel > 0.5 {
                let mut off = thumb.top() - sb_rect.top();
                let mut moved = false;
                if sb_resp.dragged() {
                    off += sb_resp.drag_delta().y;
                    moved = true;
                } else if sb_resp.clicked() {
                    if let Some(p) = sb_resp.interact_pointer_pos().filter(|p| !thumb.contains(*p)) {
                        off = p.y - sb_rect.top() - thumb.height() / 2.0;
                        moved = true;
                    }
                }
                if sb_resp.hovered() {
                    let dy = ui.input(|i| i.smooth_scroll_delta.y);
                    if dy != 0.0 {
                        off -= dy;
                        moved = true;
                    }
                }
                if moved {
                    self.cfg.freq_scroll = freq_scroll_from_offset(off, travel, low_top);
                }
            }
        }
        let blocked = blocked || sb_resp.dragged();
        let view = self.view();

        // Mouse: drag moves the picture, Shift+drag moves the second track.
        if response.dragged() && !blocked {
            let dx = response.drag_delta().x as f64 * ppp as f64 * view.step;
            if ui.input(|i| i.modifiers.shift) { self.offset -= dx } else { self.pos -= dx }
            self.clamp_pos();
        }
        if response.hovered() {
            let (scroll, zoom, shift, notches) = ui.input(|i| {
                // egui has no raw scroll delta, so read the wheel events directly.
                // Shift may turn vertical wheel motion into horizontal, so sum both axes.
                let mut notches = 0.0f32;
                for e in &i.events {
                    if let egui::Event::MouseWheel { unit, delta, .. } = e {
                        let d = delta.x + delta.y;
                        notches += match unit {
                            egui::MouseWheelUnit::Line => d,
                            egui::MouseWheelUnit::Point => d / 50.0,
                            egui::MouseWheelUnit::Page => d * 10.0,
                        };
                    }
                }
                (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift, notches)
            });
            let anchor = response.hover_pos().map(|p| ((p.x - area.left()) * ppp) as f64);
            if zoom != 1.0 {
                self.zoom_accum += zoom.ln();
                while self.zoom_accum > 0.12 {
                    self.zoom_at(1, anchor, cols);
                    self.zoom_accum -= 0.12;
                }
                while self.zoom_accum < -0.12 {
                    self.zoom_at(-1, anchor, cols);
                    self.zoom_accum += 0.12;
                }
            } else if shift {
                // Shift+wheel zooms the time axis, one level per notch.
                if notches != 0.0 {
                    self.zoom_accum += notches;
                    while self.zoom_accum >= 1.0 {
                        self.zoom_at(1, anchor, cols);
                        self.zoom_accum -= 1.0;
                    }
                    while self.zoom_accum <= -1.0 {
                        self.zoom_at(-1, anchor, cols);
                        self.zoom_accum += 1.0;
                    }
                }
            } else if scroll != Vec2::ZERO {
                let px = (scroll.x + scroll.y) as f64 * ppp as f64;
                self.pos -= px * view.step;
                self.clamp_pos();
            }
        }
        let view = self.view();

        // Ask for a new picture when something changed.
        let key = RenderKey {
            cols,
            spec_rows,
            env_rows,
            view: view.clone(),
            ids: [0, 1].map(|i| self.tracks[i].as_ref().map(|t| t.source.id())),
        };
        let versions = [0, 1].map(|i| self.tracks[i].as_ref().map_or(0, |t| t.source.version()));
        let data_changed = versions != self.last_versions && !self.last_complete;
        if self.last_key.as_ref() != Some(&key)
            || (data_changed && self.last_submit.elapsed() > Duration::from_millis(120))
        {
            self.generation += 1;
            self.renderer.submit(Request {
                generation: self.generation,
                cols,
                spec_rows,
                env_rows,
                view: view.clone(),
                tracks: self.sources(),
            });
            self.last_key = Some(key);
            self.last_versions = versions;
            self.last_submit = Instant::now();
            self.last_complete = false;
        } else if data_changed {
            ctx.request_repaint_after(Duration::from_millis(130));
        }
        if let Some(out) = self.renderer.poll() {
            if out.generation >= self.shown_generation {
                self.shown_generation = out.generation;
                if out.generation == self.generation {
                    self.last_complete = out.complete;
                }
                match &mut self.texture {
                    Some(t) => t.set(out.image, TextureOptions::NEAREST),
                    None => self.texture = Some(ctx.load_texture("spectrogram", out.image, TextureOptions::NEAREST)),
                }
            }
        }

        if self.last_complete {
            self.incomplete_since = None;
        } else {
            self.incomplete_since.get_or_insert_with(Instant::now);
        }

        // Background and picture.
        let gutter_bg = visuals.faint_bg_color;
        painter.rect_filled(full, 0.0, visuals.panel_fill);
        painter.rect_filled(Rect::from_min_max(full.min, Pos2::new(full.right(), area.top())), 0.0, gutter_bg);
        painter.rect_filled(Rect::from_min_max(Pos2::new(area.right(), area.top()), full.max), 0.0, gutter_bg);
        painter.rect_filled(Rect::from_min_max(Pos2::new(full.left(), area.top()), Pos2::new(area.left(), full.bottom())), 0.0, gutter_bg);
        painter.rect_filled(Rect::from_min_max(Pos2::new(area.left(), area.bottom()), Pos2::new(area.right(), full.bottom())), 0.0, gutter_bg);
        let light = view.light;
        {
            let track = if light { Color32::from_black_alpha(18) } else { Color32::from_white_alpha(14) };
            painter.rect_filled(bar_rect, 4.0, track);
            if let Some(len) = timeline {
                let (v0, v1) = (view.column_time(0, cols), view.column_time(cols, cols));
                let w = bar_rect.width() as f64;
                let x0 = ((v0 / len).clamp(0.0, 1.0) * w) as f32;
                let x1 = ((v1 / len).clamp(0.0, 1.0) * w) as f32;
                let width = (x1 - x0).max(6.0).min(bar_rect.width());
                let left = (bar_rect.left() + x0).min(bar_rect.right() - width);
                let active = bar_resp.hovered() || bar_resp.dragged();
                let base = visuals.selection.bg_fill;
                let color = if active {
                    Color32::from_rgb(base.r().saturating_add(40), base.g().saturating_add(40), base.b().saturating_add(40))
                } else {
                    base
                };
                painter.rect_filled(Rect::from_min_size(Pos2::new(left, bar_rect.top()), Vec2::new(width, bar_h)), 4.0, color);
            }
        }
        painter.rect_filled(area, 0.0, if light { Color32::WHITE } else { crate::render::DARK_BG });
        let tint = |a: u8| if light { Color32::from_black_alpha(a) } else { Color32::from_white_alpha(a) };
        if let Some(tex) = &self.texture {
            let size = tex.resolution_vec2() / ppp;
            painter.image(tex.id(), Rect::from_min_size(area.min, size), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        }

        let text_color = visuals.text_color();
        let weak = visuals.weak_text_color();
        let small = FontId::proportional(11.0);
        let mono = FontId::monospace(11.0);
        let grid = tint(30);
        let col_x = |c: f64| area.left() + ((c + 0.5) / ppp as f64) as f32;
        let time_x = |t: f64| col_x((t - view.pos) / view.step + (cols / 2) as f64);

        // Time grid and ruler.
        let min_gap = 110.0 * view.step * ppp as f64;
        let nice = [
            0.0005, 0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0,
            300.0, 600.0, 900.0, 1800.0, 3600.0,
        ];
        let interval = nice.iter().copied().find(|v| *v >= min_gap).unwrap_or(7200.0);
        let t0 = view.column_time(0, cols);
        let t1 = view.column_time(cols, cols);
        let mut k = (t0 / interval).floor() as i64;
        while (k as f64) * interval <= t1 {
            let t = k as f64 * interval;
            k += 1;
            let x = time_x(t);
            if x < area.left() || x > area.right() {
                continue;
            }
            painter.line_segment([Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], Stroke::new(1.0, grid));
            painter.line_segment([Pos2::new(x, area.top() - 5.0), Pos2::new(x, area.top())], Stroke::new(1.0, weak));
            painter.text(Pos2::new(x + 3.0, full.top() + 3.0), Align2::LEFT_TOP, format_time(t, interval < 1.0), mono.clone(), text_color);
        }

        // Frequency grid.
        let spec_h = spec_rect.height() as f64;
        let (fa, fb) = (view.freq_at(0.0), view.freq_at(1.0));
        let (vis_lo, vis_hi) = (fa.min(fb), fa.max(fb));
        let linear_ticks = |lo: f64, hi: f64| -> Vec<f64> {
            let step = nice_step((hi - lo) * 45.0 / spec_h.max(1.0));
            let first = (lo / step).ceil() as i64;
            (first..).map(|i| i as f64 * step).take_while(|f| *f <= hi).filter(|f| *f > 0.0 && *f < view.fmax).collect()
        };
        let ticks: Vec<f64> = if view.log_freq {
            let in_view = |f: &f64| *f >= vis_lo && *f <= vis_hi && *f < view.fmax;
            let base: Vec<f64> = [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 20000.0].into_iter().filter(in_view).collect();
            if base.len() >= 3 {
                base
            } else {
                let fine: Vec<f64> = (0..6)
                    .flat_map(|d| [1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0].map(|m| m * 10f64.powi(d)))
                    .filter(in_view)
                    .collect();
                if fine.len() >= 3 { fine } else { linear_ticks(vis_lo, vis_hi) }
            }
        } else {
            linear_ticks(vis_lo, vis_hi)
        };
        for f in ticks {
            let y = spec_rect.top() + (view.freq_to_v(f) * spec_h) as f32;
            painter.line_segment([Pos2::new(area.left(), y), Pos2::new(area.right(), y)], Stroke::new(1.0, tint(22)));
            painter.text(Pos2::new(area.left() - 6.0, y), Align2::RIGHT_CENTER, format_freq(f), small.clone(), weak);
        }
        if view.low_at_top {
            painter.text(Pos2::new(full.left() + 4.0, spec_rect.bottom() - 2.0), Align2::LEFT_BOTTOM, "Hz", small.clone(), weak);
        } else {
            painter.text(Pos2::new(full.left() + 4.0, spec_rect.top() + 2.0), Align2::LEFT_TOP, "Hz", small.clone(), weak);
        }

        // Frequency scrollbar.
        {
            let track = if light { Color32::from_black_alpha(18) } else { Color32::from_white_alpha(14) };
            painter.rect_filled(sb_rect, 4.0, track);
            let thumb = freq_thumb(sb_rect, self.cfg.freq_zoom, self.cfg.freq_scroll, self.cfg.low_frequencies_at_top);
            let base = visuals.selection.bg_fill;
            let color = if sb_resp.hovered() || sb_resp.dragged() {
                Color32::from_rgb(base.r().saturating_add(40), base.g().saturating_add(40), base.b().saturating_add(40))
            } else {
                base
            };
            painter.rect_filled(thumb, 4.0, color);
        }

        // Level meter scale.
        if env_rows > 0 {
            let (ay, by) = if meter_on_top { (env_rect.bottom(), env_rect.bottom()) } else { (env_rect.top(), env_rect.top()) };
            let stroke = if divider_active { Stroke::new(2.0, tint(140)) } else { Stroke::new(1.0, tint(70)) };
            painter.line_segment([Pos2::new(env_rect.left(), ay), Pos2::new(env_rect.right(), by)], stroke);
            for db in [-12.0f32, -24.0, -36.0, -48.0] {
                let frac = (db + render::ENV_RANGE_DB) / render::ENV_RANGE_DB * env_rect.height();
                let y = if view.meter_down { env_rect.top() + frac } else { env_rect.bottom() - frac };
                painter.line_segment([Pos2::new(area.left(), y), Pos2::new(area.right(), y)], Stroke::new(1.0, tint(18)));
                if env_rect.height() > 60.0 || db as i32 % 24 == 0 {
                    painter.text(Pos2::new(area.left() - 6.0, y), Align2::RIGHT_CENTER, format!("{db:.0}"), small.clone(), weak);
                }
            }
            if view.meter_down {
                painter.text(Pos2::new(full.left() + 4.0, env_rect.bottom() - 2.0), Align2::LEFT_BOTTOM, "dB", small.clone(), weak);
            } else {
                painter.text(Pos2::new(full.left() + 4.0, env_rect.top() + 2.0), Align2::LEFT_TOP, "dB", small.clone(), weak);
            }
        }

        // Position line (playhead) and the search range.
        let cx = col_x((cols / 2) as f64);
        if self.cfg.show_position_line {
            let c = if light { Color32::from_black_alpha(170) } else { Color32::from_white_alpha(190) };
            painter.line_segment([Pos2::new(cx, area.top()), Pos2::new(cx, area.bottom())], Stroke::new(1.0, c));
            painter.add(egui::Shape::convex_polygon(
                vec![Pos2::new(cx - 4.0, area.top() - 5.0), Pos2::new(cx + 4.0, area.top() - 5.0), Pos2::new(cx, area.top())],
                c,
                Stroke::NONE,
            ));
        }
        if self.cfg.show_search_range {
            let c = if light { Color32::from_black_alpha(60) } else { Color32::from_white_alpha(70) };
            for side in [-256.0, 256.0] {
                let x = col_x((cols / 2) as f64 + side);
                if x > area.left() && x < area.right() {
                    painter.add(egui::Shape::dashed_line(&[Pos2::new(x, area.top()), Pos2::new(x, area.bottom())], Stroke::new(1.0, c), 4.0, 4.0));
                }
            }
        }

        // Track labels and decoding progress.
        let label_bg = if light { Color32::from_white_alpha(215) } else { Color32::from_black_alpha(170) };
        let label_text = if light { Color32::from_gray(30) } else { Color32::from_gray(230) };
        let mut y = area.top() + 8.0;
        for (i, track) in self.tracks.iter().enumerate() {
            let Some(track) = track else { continue };
            let (c1, c2) = self.cfg.color_scheme.track_colors(light);
            let color = if i == 0 { c1 } else { c2 };
            let label = format!("{}   {}   {}", track.name, track.stream.describe(), track.source.kind());
            let galley = painter.layout_no_wrap(label, small.clone(), label_text);
            let mut h = galley.size().y + 8.0;
            let progress = track.progress.as_ref().filter(|p| !p.is_finished());
            if progress.is_some() {
                h += 14.0;
            }
            let width = (galley.size().x + 30.0).max(if progress.is_some() { 260.0 } else { 0.0 });
            let bg = Rect::from_min_size(Pos2::new(area.left() + 8.0, y), Vec2::new(width, h));
            paint_label_box(&painter, bg, light);
            painter.rect_filled(Rect::from_min_size(bg.min + Vec2::new(8.0, 7.0), Vec2::splat(9.0)), 2.0, color);
            painter.galley(bg.min + Vec2::new(23.0, 4.0), galley, label_text);
            if let Some(p) = progress {
                let bar = Rect::from_min_size(bg.min + Vec2::new(8.0, h - 12.0), Vec2::new(width - 16.0, 6.0));
                painter.rect_filled(bar, 3.0, Color32::from_white_alpha(40));
                match p.fraction() {
                    Some(f) => {
                        painter.rect_filled(Rect::from_min_size(bar.min, Vec2::new(bar.width() * f, bar.height())), 3.0, color);
                    }
                    None => {
                        let t = ui.input(|i| i.time) as f32;
                        let seg = bar.width() * 0.25;
                        let x = bar.left() + ((t * 0.6).fract() * (bar.width() + seg)) - seg;
                        let r = Rect::from_min_max(Pos2::new(x.max(bar.left()), bar.top()), Pos2::new((x + seg).min(bar.right()), bar.bottom()));
                        painter.rect_filled(r, 3.0, color);
                    }
                }
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            if let Some(err) = track.progress.as_ref().and_then(|p| p.error()).filter(|e| e != "cancelled") {
                painter.text(bg.right_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, format!("{}  {err}", icons::TRIANGLE_ALERT), small.clone(), icons::ORANGE);
            }
            if let Some(err) = track.on_demand.as_ref().and_then(|s| s.error()) {
                painter.text(bg.right_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, format!("{}  {err}", icons::TRIANGLE_ALERT), small.clone(), icons::ORANGE);
            }
            y += h + 6.0;
        }
        if self.cfg.decode_mode == DecodeMode::OnDemand {
            if let Some(since) = self.incomplete_since {
                let shown_after = Duration::from_millis(250);
                if since.elapsed() >= shown_after {
                    let galley = painter.layout_no_wrap(format!("{}  decoding (on demand)", icons::LOADER), small.clone(), label_text);
                    let size = galley.size() + Vec2::new(16.0, 8.0);
                    let bg = Rect::from_min_size(Pos2::new(spec_rect.left() + 8.0, spec_rect.bottom() - 8.0 - size.y), size);
                    paint_label_box(&painter, bg, light);
                    painter.galley(bg.min + Vec2::new(8.0, 4.0), galley, label_text);
                    ctx.request_repaint_after(Duration::from_millis(100));
                } else {
                    ctx.request_repaint_after(shown_after - since.elapsed());
                }
            }
        }

        // Cursor readout.
        if let Some(p) = response.hover_pos().filter(|p| area.contains(*p)) {
            let c = (p.x - area.left()) as f64 * ppp as f64;
            let t = view.pos + (c - (cols / 2) as f64) * view.step;
            let mut text = format_time(t, true);
            if p.y >= spec_rect.top() && p.y < spec_rect.bottom() {
                let f = view.freq_at(((p.y - spec_rect.top()) / spec_rect.height()) as f64);
                text += &format!("   {} Hz", f.round());
            }
            let galley = painter.layout_no_wrap(text, mono.clone(), if light { Color32::from_gray(30) } else { Color32::from_gray(235) });
            let r = Rect::from_min_size(area.right_top() + Vec2::new(-galley.size().x - 18.0, 8.0), galley.size() + Vec2::new(10.0, 6.0));
            painter.rect_filled(r, 4.0, label_bg);
            if light {
                painter.rect_stroke(r, 4.0, Stroke::new(1.0, Color32::from_black_alpha(40)), egui::StrokeKind::Inside);
            }
            painter.galley(r.min + Vec2::new(5.0, 3.0), galley, label_text);
        }

        // Zoom and brightness controls below the overview bar.
        let freq_view = self.view();
        let small = Vec2::new(row_h, row_h);
        let group_a = |this: &mut Self, ui: &mut egui::Ui| {
            let btn = |t: &str| egui::Button::new(t).min_size(small);
            if ui.add_enabled(this.cfg.zoom > -8, btn(icons::MINUS)).on_hover_text("Zoom out").clicked() {
                this.zoom(-1);
            }
            ui.label(rich(icons::RULER, icons::CYAN, "Zoom", ui))
                .on_hover_text(format!("{} (+ / - keys, Shift+wheel)", format_step(this.step())));
            if ui.add_enabled(this.cfg.zoom < 8, btn(icons::PLUS)).on_hover_text("Zoom in").clicked() {
                this.zoom(1);
            }
            ui.separator();
            if ui.add_enabled(this.cfg.brightness > 1.0, btn(icons::MINUS)).on_hover_text("Darker").clicked() {
                this.darker();
            }
            ui.label(rich(icons::CONTRAST, icons::YELLOW, "Brightness", ui))
                .on_hover_text(format!("x{:.0} (Ctrl++ / Ctrl+-)", this.cfg.brightness));
            if ui.add_enabled(this.cfg.brightness < 4000.0, btn(icons::PLUS)).on_hover_text("Brighter").clicked() {
                this.brighter();
            }
        };
        let group_b = |this: &mut Self, ui: &mut egui::Ui| {
            let btn = |t: &str| egui::Button::new(t).min_size(small);
            if ui.add_enabled(this.cfg.freq_zoom > 0, btn(icons::MINUS)).on_hover_text("Zoom the frequency axis out").clicked() {
                this.freq_zoom(-1);
            }
            let (fa, fb) = (freq_view.freq_at(0.0), freq_view.freq_at(1.0));
            ui.label(rich(icons::WAVES, icons::CYAN, "Frequency", ui)).on_hover_text(format!(
                "{} (drag the scrollbar on the right to move)",
                format_range(fa.min(fb), fa.max(fb))
            ));
            if ui.add_enabled(this.cfg.freq_zoom < 10, btn(icons::PLUS)).on_hover_text("Zoom the frequency axis in").clicked() {
                this.freq_zoom(1);
            }
            ui.add_space(-2.0);
            ui.separator();
            ui.add_space(-2.0);
            for (label, x) in [("4k", 4000u32), ("8k", 8000), ("16k", 16000), ("24k", 24000)] {
                let upfront = this.cfg.decode_mode == DecodeMode::Upfront;
                let needs = upfront && x > this.cfg.upfront_rate / 2;
                let active = this.cfg.max_frequency == x && this.cfg.freq_zoom == 0;
                let text: WidgetText = if needs { rich_after(label, icons::ZAP, icons::AMBER, ui) } else { label.into() };
                let resp = ui.add(egui::Button::new(text).selected(active).min_size(Vec2::new(0.0, row_h)));
                let resp = if needs {
                    let r = [16000u32, 32000, 48000].into_iter().find(|r| r / 2 >= x).unwrap_or(48000);
                    resp.on_hover_text(format!(
                        "Needs Upfront {} kHz: switches decoding and re-decodes the files (cached)",
                        r / 1000
                    ))
                } else {
                    resp.on_hover_text(format!("Show 0-{} kHz", x / 1000))
                };
                if resp.clicked() {
                    if needs {
                        let r = [16000u32, 32000, 48000].into_iter().find(|r| r / 2 >= x).unwrap_or(48000);
                        this.set_decode(DecodeMode::Upfront, r);
                        this.info(format!("Switched to Upfront {} kHz for the 0-{} kHz view", r / 1000, x / 1000));
                    }
                    this.cfg.max_frequency = x;
                    this.cfg.freq_zoom = 0;
                    this.cfg.freq_scroll = 0.0;
                }
            }
        };
        let row_clip = row_rect.intersect(ui.clip_rect());
        let row1_rect = Rect::from_min_size(row_rect.min, Vec2::new(row_rect.width(), row_h));
        let row2_rect = Rect::from_min_size(row_rect.min + Vec2::new(0.0, row_h + bar_gap), Vec2::new(row_rect.width(), row_h));
        let mut widths = [0.0_f32; 2];
        if controls_wrapped {
            ui.scope_builder(egui::UiBuilder::new().max_rect(row1_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.set_clip_rect(row_clip);
                widths[0] = ui.horizontal(|ui| group_a(self, ui)).response.rect.width();
            });
            ui.scope_builder(egui::UiBuilder::new().max_rect(row2_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.set_clip_rect(row_clip);
                widths[1] = ui.horizontal(|ui| group_b(self, ui)).response.rect.width();
            });
        } else {
            ui.scope_builder(egui::UiBuilder::new().max_rect(row_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.set_clip_rect(row_clip);
                widths[0] = ui.horizontal(|ui| group_a(self, ui)).response.rect.width();
                ui.separator();
                widths[1] = ui.horizontal(|ui| group_b(self, ui)).response.rect.width();
            });
        }
        if (widths[0] - self.controls_widths[0]).abs() > 0.5 || (widths[1] - self.controls_widths[1]).abs() > 0.5 {
            self.controls_widths = widths;
            ctx.request_repaint();
        }

        if self.tracks.iter().all(Option::is_none) {
            self.welcome(&ctx, area.center());
        }
    }

    // ---------------------------------------------------------------- windows

    fn windows(&mut self, ctx: &egui::Context) {
        if let Some(picker) = &mut self.picker {
            let mut open = true;
            let mut chosen = None;
            egui::Window::new(RichText::new(format!("{}  Choose an audio stream", icons::AUDIO_WAVEFORM)))
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label(picker.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                    ui.add_space(6.0);
                    for (i, s) in picker.streams.iter().enumerate() {
                        ui.radio_value(&mut picker.choice, i, format!("#{}  {}", i + 1, s.describe()));
                    }
                    ui.add_space(8.0);
                    if ui.button(rich(icons::FOLDER_OPEN, icons::AMBER, "Open", ui)).clicked() {
                        chosen = Some(picker.choice);
                    }
                });
            if let Some(i) = chosen {
                let p = self.picker.take().unwrap();
                let stream = p.streams[i].clone();
                self.load_track(p.slot, p.path, stream);
            } else if !open {
                self.picker = None;
            }
        }

        if self.show_shortcuts {
            let mut open = true;
            // A resizable Window keeps its width/height at the default size and never grows
            // to fit a ScrollArea, so measure the content and pass the size explicitly.
            let body = egui::TextStyle::Body.resolve(&ctx.global_style());
            let style = ctx.global_style();
            let item_gap = style.spacing.item_spacing.y;
            let (mut key_w, mut what_w, mut content_h) = (0.0f32, 0.0f32, 0.0f32);
            ctx.fonts_mut(|f| {
                for (keys, what) in SHORTCUTS {
                    let mut keys_h = 0.0;
                    for (i, k) in keys.iter().enumerate() {
                        let g = f.layout_no_wrap((*k).to_owned(), body.clone(), Color32::WHITE);
                        key_w = key_w.max(g.size().x);
                        keys_h += g.size().y + if i > 0 { item_gap } else { 0.0 };
                    }
                    let g = f.layout_no_wrap((*what).to_owned(), body.clone(), Color32::WHITE);
                    what_w = what_w.max(g.size().x);
                    content_h += keys_h.max(g.size().y) + 4.0;
                }
            });
            let margin = style.spacing.window_margin.sum();
            let title_h = style.spacing.interact_size.y + item_gap + 4.0;
            let bar = style.spacing.scroll.bar_width + style.spacing.scroll.bar_inner_margin + style.spacing.scroll.bar_outer_margin;
            let want_w = (key_w + what_w + 18.0 + margin.x + bar + 8.0).ceil();
            let want_h = (content_h + margin.y + title_h + bar + 8.0).ceil().min((ctx.content_rect().height() * 0.85).floor());
            egui::Window::new(RichText::new(format!("{}  Keyboard shortcuts", icons::KEYBOARD)))
                .collapsible(false)
                .resizable(true)
                .default_size([want_w, want_h])
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                        egui::Grid::new("keys").num_columns(2).spacing([18.0, 4.0]).striped(true).show(ui, |ui| {
                            for (keys, what) in SHORTCUTS {
                                // ui.vertical fills the whole cell and lays out from the top, so
                                // the description lines up with the first key line.
                                ui.vertical(|ui| {
                                    for k in *keys {
                                        ui.add(egui::Label::new(RichText::new(*k).strong()).extend());
                                    }
                                });
                                ui.vertical(|ui| {
                                    ui.add(egui::Label::new(*what).extend());
                                });
                                ui.end_row();
                            }
                        });
                    });
                });
            self.show_shortcuts = open;
        }

        if self.show_about {
            let mut open = true;
            egui::Window::new("About")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        if let Some(logo) = &self.logo {
                            ui.add(egui::Image::new((logo.id(), Vec2::splat(96.0))));
                        }
                        ui.label(RichText::new(format!("pitchcompare {VERSION}")).size(20.0).strong());
                        ui.label("Compare the pitch and speed of two audio tracks.");
                        ui.label(RichText::new("Based on the ideas of compare2 from hdaudio-tools.").weak());
                        let repo = env!("CARGO_PKG_REPOSITORY");
                        ui.hyperlink_to(repo.trim_start_matches("https://"), repo);
                        ui.add_space(6.0);
                        let ff = self.tools.as_ref().map_or("not found".to_owned(), |t| t.ffmpeg.display().to_string());
                        ui.label(RichText::new(format!("ffmpeg: {ff}")).weak());
                        let cfg = crate::config::path().map_or("-".to_owned(), |p| p.display().to_string());
                        ui.label(RichText::new(format!("config: {cfg}")).weak());
                        ui.label(RichText::new("Icons: Lucide (ISC license)").weak());
                    });
                });
            self.show_about = open;
        }

        if self.show_changelog {
            let mut open = true;
            let mut retry = false;
            let changelog = &self.changelog;
            egui::Window::new(RichText::new(format!("{}  Changelog", icons::SCROLL_TEXT)))
                .collapsible(false)
                .resizable(true)
                .default_size([560.0, 420.0])
                .open(&mut open)
                .show(ctx, |ui| match changelog {
                    ChangelogState::Idle | ChangelogState::Loading(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Loading the changelog from GitHub\u{2026}");
                        });
                    }
                    ChangelogState::Loaded(text) => {
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                            changelog_ui(ui, text, self.cfg.font);
                        });
                    }
                    ChangelogState::Failed(e) => {
                        ui.label(RichText::new(format!("Could not load the changelog: {e}")).weak());
                        if ui.button("Retry").clicked() {
                            retry = true;
                        }
                        ui.hyperlink_to("Open it on GitHub", changelog_page_url());
                    }
                });
            self.show_changelog = open;
            if retry {
                self.start_changelog_fetch();
            }
        }

        if self.show_update {
            let mut open = true;
            let mut close = false;
            let mut update = false;
            let mut running = false;
            let text = match &self.changelog {
                ChangelogState::Loaded(t) => changelog_since_current(t),
                _ => String::new(),
            };
            egui::Window::new(RichText::new(format!("{}  Update available", icons::SCROLL_TEXT)))
                .collapsible(false)
                .resizable(true)
                .default_size([560.0, 420.0])
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::Panel::bottom("update_buttons").show_separator_line(false).show(ui, |ui| {
                        ui.add_space(6.0);
                        match &self.update {
                            UpdateState::Running { progress, version, .. } => {
                                running = true;
                                let done = progress.done.load(Ordering::Relaxed);
                                let total = progress.total.load(Ordering::Relaxed);
                                if progress.installing.load(Ordering::Relaxed) {
                                    ui.label("Installing\u{2026}");
                                    ui.add(egui::ProgressBar::new(1.0));
                                } else {
                                    ui.label(format!("Downloading pitchcompare {version}\u{2026}"));
                                    if total > 0 {
                                        ui.add(egui::ProgressBar::new((done as f32 / total as f32).min(1.0)).show_percentage());
                                    } else {
                                        ui.add(egui::ProgressBar::new(0.0).animate(true));
                                    }
                                }
                                ui.add_space(4.0);
                            }
                            UpdateState::Failed(e) => {
                                ui.colored_label(ui.visuals().error_fg_color, e.as_str());
                                ui.hyperlink_to("Download it from the releases page", releases_url());
                                ui.add_space(4.0);
                            }
                            UpdateState::Idle => {}
                        }
                        ui.horizontal(|ui| {
                            if ui.add_enabled(!running, egui::Button::new("Update")).clicked() {
                                update = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        changelog_ui(ui, &text, self.cfg.font);
                    });
                });
            let mut keep_open = open && !close;
            if update {
                if let Some(target) = update::supported() {
                    self.start_update(target);
                } else {
                    ctx.open_url(egui::OpenUrl::new_tab(releases_url()));
                    keep_open = false;
                }
            }
            if !keep_open {
                if let UpdateState::Running { progress, .. } = &self.update {
                    progress.cancel.store(true, Ordering::Relaxed);
                } else {
                    self.update = UpdateState::Idle;
                }
                self.show_update = false;
            }
        }
    }

    fn message_bar(&mut self, ui: &mut egui::Ui) {
        if let Some((_, is_error, at)) = &self.message {
            if at.elapsed() > Duration::from_secs(if *is_error { 12 } else { 5 }) {
                self.message = None;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let (glyph, color, text) = match self.cfg.decode_mode {
                DecodeMode::Upfront => (icons::ZAP, icons::AMBER, format!("Upfront {} kHz mono", self.cfg.upfront_rate / 1000)),
                DecodeMode::OnDemand => (icons::AUDIO_LINES, icons::SKY, "On demand".to_owned()),
            };
            ui.label(text);
            ui.label(icon(glyph, color));
            if self.searching.is_some() {
                ui.add_space(8.0);
                ui.label("searching");
                ui.spinner();
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| match &self.message {
                Some((text, is_error, _)) => {
                    let (glyph, color) = if *is_error { (icons::TRIANGLE_ALERT, icons::ORANGE) } else { (icons::INFO, icons::SKY) };
                    ui.label(icon(glyph, color));
                    ui.label(text.as_str());
                }
                None => {
                    ui.label(RichText::new("F1: keyboard shortcuts").weak());
                }
            });
        });
        if self.message.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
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

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if dropped.is_empty() {
            return;
        }
        let mut slots = if dropped.len() >= 2 {
            vec![0, 1]
        } else if self.tracks[0].is_none() {
            vec![0]
        } else {
            vec![1]
        };
        for path in dropped.into_iter().take(2) {
            let slot = slots.remove(0);
            self.open_path(slot, path);
            if self.picker.is_some() {
                break;
            }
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

const SHORTCUTS: &[(&[&str], &str)] = &[
    (&["Mouse wheel", "Drag", "Drag in the overview bar"], "Move the timeline"),
    (&["Left / Right"], "Move by 1 column (picture moves with the arrow)"),
    (&["Up / Down"], "Move by 10 columns"),
    (&["PgUp / PgDn"], "Move by 100 columns"),
    (&["[ / ]"], "Move by 1000 columns"),
    (
        &["Shift + the keys above", "Shift + drag"],
        "Move only the second track",
    ),
    (&["Click in the overview bar"], "Jump to that time"),
    (&["Home / End, 0"], "Go to the start / end"),
    (&["1 ... 9"], "Go to 10% ... 90%"),
    (&["Shift+0"], "Reset the delay"),
    (&["+ / -", "Shift + wheel / pinch"], "Zoom the time axis around the mouse pointer"),
    (&["Ctrl + / Ctrl -"], "Brighter / darker"),
    (&["R"], "Cycle resample, time-stretch, untouched"),
    (&["S"], "Search the delay (one column precision)"),
    (&["Shift+S"], "Search the delay to 1 ms"),
    (&["Ctrl+S"], "Search the delay to 1 sample"),
    (&["E"], "Cycle the level meter: RMS, peak, off"),
    (&["Ctrl+O / Ctrl+Shift+O"], "Open the original / second track"),
    (&["Wheel on the frequency scrollbar"], "Scroll the frequency range"),
    (&["Drag the divider"], "Resize the spectrogram and the level meter"),
    (&["F1"], "Show this list"),
];

fn fps_editor(ui: &mut egui::Ui, id: &str, caption: &str, text: &mut String, hint: &str) -> bool {
    let mut changed = false;
    ui.label(RichText::new(caption).weak());
    let frame = egui::Frame::new()
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(ui.visuals().widgets.inactive.corner_radius)
        .fill(ui.visuals().extreme_bg_color)
        .inner_margin(2.0);
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let current = fps::preset_name(text).unwrap_or("Custom");
            egui::ComboBox::from_id_salt(("fps", id))
                .selected_text(current)
                .width(62.0)
                .show_ui(ui, |ui| {
                    for p in fps::PRESETS {
                        let label = format!("{}  ({})", p.name, p.value);
                        if ui.selectable_label(current == p.name, label).clicked() {
                            *text = p.value.to_owned();
                            changed = true;
                        }
                    }
                })
                .response
                .on_hover_text(hint);
            let valid = fps::parse(text).is_some();
            let h = ui.spacing().interact_size.y;
            let mut edit = egui::TextEdit::singleline(text)
                .desired_width(82.0)
                .font(egui::TextStyle::Button)
                .min_size(egui::vec2(0.0, h))
                .margin(egui::Margin::symmetric(4, 2))
                .align(egui::Align2::LEFT_CENTER);
            if !valid {
                edit = edit.text_color(icons::RED);
            }
            if ui.add(edit).on_hover_text(format!("{hint}. Type a number or a fraction like 24000/1001.")).changed() {
                changed = true;
            }
        });
    });
    changed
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
