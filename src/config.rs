//! `config.toml`, stored next to the executable; inside a macOS app bundle in
//! `~/Library/Application Support/hdsync` (an update replaces the bundle).

use crate::i18n::{tr, trf, Lang};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontChoice {
    /// Bundled Inter and JetBrains Mono.
    #[serde(rename = "inter-jetbrains")]
    InterJetBrains,
    /// Bundled IBM Plex Sans and IBM Plex Mono.
    #[serde(rename = "ibm-plex")]
    Plex,
    /// Bundled Geist and Geist Mono.
    #[serde(rename = "geist")]
    Geist,
    /// Bundled Fira Sans and Fira Code.
    #[serde(rename = "fira")]
    Fira,
    /// egui's built-in fonts (Ubuntu and Hack).
    Egui,
    /// The system's UI and monospace fonts.
    System,
}

impl FontChoice {
    /// All choices in menu order.
    pub const ALL: [FontChoice; 6] = [
        Self::InterJetBrains,
        Self::Plex,
        Self::Geist,
        Self::Fira,
        Self::Egui,
        Self::System,
    ];

    /// Whether the font has the characters of the language.
    pub fn supports(self, lang: Lang) -> bool {
        let cjk = matches!(lang, Lang::Ja | Lang::Ko | Lang::ZhHans | Lang::ZhHant);
        match self {
            Self::InterJetBrains | Self::System => true,
            Self::Plex | Self::Geist | Self::Fira => !cjk && !matches!(lang, Lang::Vi | Lang::Ru | Lang::Uk),
            Self::Egui => !cjk && lang != Lang::Vi,
        }
    }

    /// The font that is installed for `lang`: this one, or Inter + JetBrains Mono if it lacks the language.
    pub fn effective(self, lang: Lang) -> Self {
        if self.supports(lang) { self } else { Self::InterJetBrains }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fira => "Fira Sans + Fira Code",
            Self::Plex => "IBM Plex Sans + IBM Plex Mono",
            Self::InterJetBrains => "Inter + JetBrains Mono",
            Self::Geist => "Geist + Geist Mono",
            Self::Egui => tr("egui default"),
            Self::System => tr("System default"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StretchMode {
    /// Second track read faster or slower by the ratio: timing and pitch change.
    Resample,
    /// Timing scaled by the ratio, spectrum untouched: pitch stays.
    TimeStretch,
    /// No correction at all.
    Untouched,
}

impl StretchMode {
    pub fn next(self) -> Self {
        match self {
            Self::Resample => Self::TimeStretch,
            Self::TimeStretch => Self::Untouched,
            Self::Untouched => Self::Resample,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Resample => tr("Resample (sox speed)"),
            Self::TimeStretch => tr("Time-stretch (sox tempo)"),
            Self::Untouched => tr("Untouched"),
        }
    }
    /// What the mode does to the audio, shown as hover text.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Resample => tr("The audio is resampled without pitch correction, so its pitch changes in proportion to the length"),
            Self::TimeStretch => tr("The length changes and the pitch is corrected in proportion, so the pitch stays as it was"),
            Self::Untouched => tr("The length of the audio is not changed"),
        }
    }
}

/// How the menu and button icons are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IconStyle {
    Colored,
    Monochrome,
    None,
}

/// Music note marks at the right edge of the spectrogram.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteMarks {
    Off,
    /// Concert pitch, A4 = 440 Hz.
    A440,
    /// A4 = 432 Hz.
    A432,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Envelope {
    /// Only read from old configs (`envelope = "off"`): loads as `Rms` with `show_level_meter = false`.
    Off,
    Rms,
    Peak,
}

impl Envelope {
    pub fn next(self) -> Self {
        match self {
            Self::Off | Self::Peak => Self::Rms,
            Self::Rms => Self::Peak,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => tr("Off"),
            Self::Rms => tr("RMS level"),
            Self::Peak => tr("Peak level"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Normalize {
    Off,
    Peak,
    Lufs,
}

/// The audio format of the export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Wav,
    Flac,
    Ac3,
    Eac3,
    Aac,
    Opus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorScheme {
    /// Track 1 red, track 2 green, pure yellow where they match (exactly as in hdaudio-tools).
    #[serde(rename = "hdaudio-tools")]
    HdaudioTools,
    /// Like hdaudio-tools, with a darker yellow (#f2cc00) where the tracks match.
    #[serde(rename = "hdaudio-tools-improved")]
    HdaudioToolsImproved,
    /// Track 1 orange, track 2 blue, neutral (white on dark, black on light) where they match.
    Hdsync,
    /// The user's own colours: `custom_original`, `custom_overlap` and `custom_second`.
    #[serde(rename = "custom")]
    Custom,
}

/// An 8-bit sRGB colour, written in `config.toml` as `"#rrggbb"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Rgb(pub [u8; 3]);

impl From<Rgb> for String {
    fn from(c: Rgb) -> String {
        format!("#{:02x}{:02x}{:02x}", c.0[0], c.0[1], c.0[2])
    }
}

impl TryFrom<String> for Rgb {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        let err = || format!("invalid colour {text:?}, expected #rrggbb");
        let hex = text.trim().strip_prefix('#').ok_or_else(err)?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err());
        }
        let v = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| err());
        Ok(Rgb([v(0)?, v(2)?, v(4)?]))
    }
}

/// How ffmpeg, ffprobe and sox are found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolsMode {
    /// The tools folder, the folder of hdsync, PATH, Homebrew.
    Auto,
    /// Only `ffmpeg_path` and `sox_path`.
    Manual,
    /// Only the tools folder, where Tools setup downloads them.
    Downloaded,
}

/// The program that shows the video.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoPlayer {
    /// mpv, started by hdsync and driven through its IPC (the built-in window when it is not found).
    Mpv,
    /// hdsync's own video window.
    Builtin,
}

/// How the built-in video window decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoDecoding {
    /// The graphics card first, the processor when that fails.
    Gpu,
    /// The processor only.
    Cpu,
}

/// Unit of the movement key steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepUnit {
    /// Columns of the picture: the steps follow the time zoom.
    Columns,
    /// Milliseconds, whatever the zoom.
    Ms,
}

/// What new gaps get.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GapDefault {
    Repeat,
    Silence,
    Original,
    /// The settings of the gap created or edited last.
    Last,
}

/// The remembered settings of a gap (times in ms).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GapLast {
    pub mode: crate::cut::GapMode,
    pub fade_ms: f32,
    pub crossfade_ms: f32,
    /// Absent in configs of 0.15.0 and older.
    #[serde(default = "default_repeat_crossfade_ms")]
    pub repeat_crossfade_ms: f32,
    /// Absent in configs of 0.15.0 and older.
    #[serde(default = "default_repeats")]
    pub repeats: u32,
}

fn default_repeat_crossfade_ms() -> f32 {
    10.0
}

fn default_repeats() -> u32 {
    1
}

impl GapLast {
    fn fill(&self) -> crate::cut::GapFill {
        crate::cut::GapFill {
            mode: self.mode,
            fade: self.fade_ms as f64 / 1000.0,
            crossfade: self.crossfade_ms as f64 / 1000.0,
            repeat_crossfade: self.repeat_crossfade_ms as f64 / 1000.0,
            repeats: self.repeats.clamp(1, crate::cut::MAX_REPEATS),
        }
    }
}

/// Where C, S (all variants) and T act.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionAt {
    /// The key arms the action: the next click in the comparison does it at the clicked time.
    Click,
    /// The key acts at once at the mouse (at the position line when the mouse is not over the comparison).
    Mouse,
    /// The key acts at once at the position line.
    Position,
}

/// What P, O, L and the play button play.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlayMode {
    /// Only the second track, in both ears.
    Second,
    /// Both tracks at the same time, mixed in the middle.
    Both,
    /// The original left, the second track right.
    Split,
}

pub const DEFAULT_MOVE_STEPS: [f64; 4] = [1.0, 10.0, 100.0, 1000.0];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: Theme,
    /// Language of the UI (`en`, `hu`, `de`, `zh-hans`, ...; see `Lang`).
    pub language: Lang,
    /// UI scaling in percent: 80 to 150 in steps of 10.
    pub ui_scale: u32,
    pub font: FontChoice,
    pub stretch_mode: StretchMode,
    /// Frame-based editing in Untouched mode: delays and cuts move in whole frames of the second track.
    pub frame_based: bool,
    /// Frame-based editing: fills from the original are copied frame for frame from its stream, when its frames fit.
    pub frame_copy_fills: bool,
    /// Frame rate the second track was made for, e.g. "25".
    pub input_fps: String,
    /// Frame rate to compare against, e.g. "24000/1001".
    pub output_fps: String,
    /// Each column is 10 ms * 2^-zoom.
    pub zoom: i32,
    /// Average spectrogram brightness (compare2 default: 32).
    pub brightness: f32,
    /// What the level meter shows: `rms` or `peak` (`off` in old configs means `rms` with `show_level_meter = false`).
    pub envelope: Envelope,
    /// Show the spectrogram pane (at least one of the three panes stays visible).
    pub show_spectrogram: bool,
    /// Show the level meter pane.
    pub show_level_meter: bool,
    /// Show the waveform pane.
    pub show_waveform: bool,
    /// Fraction of the picture height used by the waveform (0.05 to 0.6).
    pub waveform_fraction: f32,
    /// Colours of the two tracks in the comparison: `hdaudio-tools`, `hdaudio-tools-improved`, `hdsync` or `custom`.
    pub color_scheme: ColorScheme,
    /// Custom scheme: track 1 colour.
    pub custom_original: Rgb,
    /// Custom scheme: colour where both tracks match.
    pub custom_overlap: Rgb,
    /// Custom scheme: track 2 colour.
    pub custom_second: Rgb,
    pub log_frequency: bool,
    pub max_frequency: u32,
    /// Note names with ticks at the right of the spectrogram: `off`, `a440` or `a432` (A4 tuning).
    pub note_marks: NoteMarks,
    /// Vertical zoom step, 0..=10; the visible span is 2^(-freq_zoom/2) of the axis.
    pub freq_zoom: i32,
    /// Position of the visible frequency window as a fraction of the scrollable range, 0..=1 (0 = low end).
    pub freq_scroll: f64,
    pub fft_window_ms: f32,
    /// Shorten the FFT window when zoomed in on time (more time detail, less frequency detail).
    pub fft_window_follows_zoom: bool,
    /// Menu and button icons: `colored`, `monochrome` (text colour) or `none` (no decorative icons).
    pub icons: IconStyle,
    /// Draw the position line at the centre of the comparison area.
    pub show_position_line: bool,
    /// Fraction of the picture height used by the level meter (0.05 to 0.6).
    pub meter_fraction: f32,
    /// Low frequencies at the top of the spectrogram (default: false; compare2 draws them at the top).
    pub low_frequencies_at_top: bool,
    /// Level meter bars grow downward from the top edge (compare2 default: false).
    pub meter_grows_down: bool,
    /// Level meter with a linear amplitude scale instead of dB.
    pub meter_linear: bool,
    /// Old setting (level meter above the spectrogram): only read to migrate a config without `pane_order`.
    #[serde(skip_serializing)]
    pub meter_on_top: bool,
    /// Pane order from top to bottom: each of `spectrogram`, `level_meter` and `waveform` exactly once.
    pub pane_order: Vec<String>,
    /// Unit of `move_steps`.
    pub step_unit: StepUnit,
    /// Steps of Left / Right, Up / Down, PgUp / PgDn and [ / ] (also with Shift), in `step_unit`.
    pub move_steps: [f64; 4],
    /// Where C, S and T act: where you click, or at the position line. Older configs call this `cut_at`.
    #[serde(alias = "cut_at")]
    pub action_at: ActionAt,
    /// Columns of the first track the delay search compares and the pitch match looks at (64 to 4096).
    pub search_window_columns: usize,
    /// What new gaps get: `repeat`, `silence`, `original` (with the settings below) or `last` (the settings of the
    /// gap created or edited last).
    pub gap_default: GapDefault,
    /// The mode whose settings the menu shows while `gap_default` is `last`: the one chosen last among the three.
    pub gap_menu_mode: crate::cut::GapMode,
    /// Silence at new gaps: fade-out of the left segment and fade-in of the right one in ms, 0..=500.
    pub gap_fade_ms: f32,
    /// Original at new gaps: crossfade length in ms, 0..=2000.
    pub gap_crossfade_ms: f32,
    /// Repeat at new gaps: crossfade length in ms, 0..=2000.
    pub gap_repeat_crossfade_ms: f32,
    /// Repeat at new gaps: how many times the copied audio plays, 1..=100 (limited by the gap when it is used).
    pub gap_repeats: u32,
    /// The settings of the gap created or edited last (absent: none yet).
    pub gap_last: Option<GapLast>,
    /// Export window: the format, `wav`, `flac`, `ac3`, `eac3`, `aac` or `opus`.
    pub export_format: ExportFormat,
    /// WAV: 16, 24 or 32 (float) bits.
    pub export_wav_bits: u32,
    /// FLAC: 16 or 24 bits.
    pub export_flac_bits: u32,
    /// FLAC: compression level, 0..=12.
    pub export_flac_level: u32,
    /// Bitrates in kb/s for the whole stream; 0: the default for the channel count.
    pub export_ac3_bitrate: u32,
    pub export_eac3_bitrate: u32,
    pub export_aac_bitrate: u32,
    pub export_opus_bitrate: u32,
    /// AC-3 and E-AC-3 dialogue level in dB, -31..=-1.
    pub export_dialnorm: i32,
    /// Normalization of the export: `off`, `peak` or `lufs`.
    pub export_normalize: Normalize,
    /// Sample peak target in dBFS, -20..=0.
    pub export_peak_db: f64,
    /// Integrated loudness target in LUFS, -40..=-5.
    pub export_lufs: f64,
    /// True-peak ceiling of the loudness normalization in dBTP, -10..=0.
    pub export_tp_ceiling: f64,
    /// The Command popup shows the full paths of ffmpeg and sox.
    pub command_full_paths: bool,
    /// Length of the P / O / L playback in seconds.
    pub play_seconds: f64,
    /// Master volume of the playback in dB, -40..=0 (-40 is almost silent); not used by the export.
    pub play_volume_db: f32,
    /// What P, O, L and the play button play.
    pub play_mode: PlayMode,
    /// How ffmpeg, ffprobe and sox are found: `auto` (the tools folder, the folder of hdsync, PATH,
    /// Homebrew), `manual` (`ffmpeg_path` and `sox_path`), `downloaded` (only the tools folder
    /// where Tools setup downloads them).
    pub tools_mode: ToolsMode,
    /// Manual mode: the folder of ffmpeg and ffprobe, or ffmpeg's file. Remembered in the other modes.
    pub ffmpeg_path: String,
    /// Manual mode: sox's file or its folder. Empty: sox is searched automatically.
    pub sox_path: String,
    pub last_dir: String,
    pub window_width: f32,
    pub window_height: f32,
    /// The video preview window is on (View > Video preview, V).
    pub video_preview: bool,
    /// Size of the video window at 100% scaling, in pixels.
    pub video_width: f32,
    pub video_height: f32,
    /// Position of the video window (only where the system reports window positions; absent: the system places it).
    pub video_x: Option<f32>,
    pub video_y: Option<f32>,
    /// The program of the video preview (V).
    pub video_player: VideoPlayer,
    /// mpv's file or folder; empty: found automatically.
    pub mpv_path: String,
    /// Decoding of the built-in video window.
    pub video_decoding: VideoDecoding,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            language: Lang::En,
            ui_scale: 100,
            font: FontChoice::InterJetBrains,
            stretch_mode: StretchMode::Resample,
            frame_based: false,
            frame_copy_fills: false,
            input_fps: "25".into(),
            output_fps: "24000/1001".into(),
            zoom: 0,
            brightness: 32.0,
            envelope: Envelope::Rms,
            show_spectrogram: true,
            show_level_meter: true,
            show_waveform: true,
            waveform_fraction: 0.20,
            color_scheme: ColorScheme::HdaudioTools,
            custom_original: Rgb([255, 0, 0]),
            custom_overlap: Rgb([242, 204, 0]),
            custom_second: Rgb([0, 255, 0]),
            log_frequency: false,
            max_frequency: 8000,
            note_marks: NoteMarks::A440,
            freq_zoom: 0,
            freq_scroll: 0.0,
            fft_window_ms: 40.0,
            fft_window_follows_zoom: true,
            icons: IconStyle::Colored,
            show_position_line: true,
            meter_fraction: 0.15,
            low_frequencies_at_top: false,
            meter_grows_down: false,
            meter_linear: false,
            meter_on_top: false,
            pane_order: default_pane_order(),
            step_unit: StepUnit::Columns,
            move_steps: DEFAULT_MOVE_STEPS,
            action_at: ActionAt::Click,
            search_window_columns: crate::search::WINDOW,
            gap_default: GapDefault::Silence,
            gap_menu_mode: crate::cut::GapMode::Silence,
            gap_fade_ms: 10.0,
            gap_crossfade_ms: 200.0,
            gap_repeat_crossfade_ms: 10.0,
            gap_repeats: 1,
            gap_last: None,
            export_format: ExportFormat::Wav,
            export_wav_bits: 24,
            export_flac_bits: 24,
            export_flac_level: 5,
            export_ac3_bitrate: 0,
            export_eac3_bitrate: 0,
            export_aac_bitrate: 0,
            export_opus_bitrate: 0,
            export_dialnorm: -31,
            export_normalize: Normalize::Off,
            export_peak_db: -3.0,
            export_lufs: -23.0,
            export_tp_ceiling: -1.0,
            command_full_paths: false,
            play_seconds: crate::playback::DEFAULT_SECONDS,
            play_volume_db: 0.0,
            play_mode: PlayMode::Split,
            tools_mode: ToolsMode::Auto,
            ffmpeg_path: String::new(),
            sox_path: String::new(),
            last_dir: String::new(),
            window_width: 1400.0,
            window_height: 820.0,
            video_preview: false,
            video_width: 640.0,
            video_height: 360.0,
            video_x: None,
            video_y: None,
            video_player: VideoPlayer::Mpv,
            mpv_path: String::new(),
            video_decoding: VideoDecoding::Gpu,
        }
    }
}

pub const PANE_NAMES: [&str; 3] = ["spectrogram", "level_meter", "waveform"];

pub fn default_pane_order() -> Vec<String> {
    PANE_NAMES.iter().map(|s| s.to_string()).collect()
}

/// True when `order` names each pane exactly once.
pub fn valid_pane_order(order: &[String]) -> bool {
    order.len() == 3 && PANE_NAMES.iter().all(|n| order.iter().filter(|o| o.as_str() == *n).count() == 1)
}

pub fn path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    path_for(cfg!(target_os = "macos"), &exe, home.as_deref())
}

fn path_for(mac: bool, exe: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if mac && crate::update::bundle_from_exe(exe).is_some() {
        return Some(home?.join("Library/Application Support/hdsync/config.toml"));
    }
    Some(exe.parent()?.join("config.toml"))
}

/// Copies a config that is still at the `old` place when there is none at the `new` one.
fn take_over(old: &Path, new: &Path) {
    if old == new || new.exists() || !old.is_file() {
        return;
    }
    let result = new.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::copy(old, new));
    if let Err(e) = result {
        eprintln!("cannot take over {}: {e}", old.display());
    }
}

/// A config.toml that could not be read.
pub struct Broken {
    pub error: String,
    /// It was copied to config.toml.bak.
    pub kept: bool,
}

/// The FFT window lengths (ms) of the View menu.
pub const FFT_WINDOW_CHOICES: [f32; 8] = [10.0, 20.0, 30.0, 40.0, 60.0, 80.0, 100.0, 120.0];

/// The menu choice nearest to `ms` (the smaller on a tie); the default for a value that is not a number.
pub fn nearest_fft_window(ms: f32) -> f32 {
    if !ms.is_finite() {
        return 40.0;
    }
    let mut best = FFT_WINDOW_CHOICES[0];
    for c in FFT_WINDOW_CHOICES {
        if (c - ms).abs() < (best - ms).abs() {
            best = c;
        }
    }
    best
}

impl Config {
    /// The pane order as indices (0 = spectrogram, 1 = level meter, 2 = waveform); the default if invalid.
    pub fn pane_order_indices(&self) -> [usize; 3] {
        if !valid_pane_order(&self.pane_order) {
            return [0, 1, 2];
        }
        let mut out = [0usize; 3];
        for (o, n) in out.iter_mut().zip(&self.pane_order) {
            *o = PANE_NAMES.iter().position(|p| p == n).unwrap_or(0);
        }
        out
    }

    /// Stores the pane order given as indices.
    pub fn set_pane_order(&mut self, order: [usize; 3]) {
        self.pane_order = order.iter().map(|&i| PANE_NAMES[i].to_string()).collect();
    }

    /// Validates `pane_order`; without the key an old `meter_on_top = true` puts the level meter first.
    fn migrate_pane_order(&mut self, has_key: bool) {
        if !has_key || !valid_pane_order(&self.pane_order) {
            self.pane_order = if !has_key && self.meter_on_top {
                vec!["level_meter".into(), "spectrogram".into(), "waveform".into()]
            } else {
                default_pane_order()
            };
        }
    }

    /// Without `gap_repeat_crossfade_ms` (a config of 0.15.0 or older) a Silence fade of exactly 5 ms, the old
    /// default, becomes the new default of 10 ms, also in `gap_last`. Once the key exists nothing changes.
    fn migrate_gap_fades(&mut self, has_key: bool) {
        if has_key {
            return;
        }
        let new = Self::default().gap_fade_ms;
        if self.gap_fade_ms == 5.0 {
            self.gap_fade_ms = new;
        }
        if let Some(l) = self.gap_last.as_mut().filter(|l| l.fade_ms == 5.0) {
            l.fade_ms = new;
        }
    }

    /// A config of 0.20.0 or older (it has the key `export_true_peak`, removed since) with the old peak target of
    /// exactly -1.0 dBFS gets the new default of -3.0; any other target stays.
    fn migrate_peak_target(&mut self, had_true_peak: bool) {
        if had_true_peak && self.export_peak_db == -1.0 {
            self.export_peak_db = Self::default().export_peak_db;
        }
    }

    /// The config of `text`, with the values of older versions migrated and those out of range brought back.
    fn parse(text: &str) -> Result<Self, toml::de::Error> {
        let mut c: Self = toml::from_str(text)?;
        // Configs of older versions have no `tools_mode`: a set ffmpeg_path meant manual.
        let has_mode = text.parse::<toml::Table>().is_ok_and(|t| t.contains_key("tools_mode"));
        if !has_mode && !c.ffmpeg_path.trim().is_empty() {
            c.tools_mode = ToolsMode::Manual;
        }
        // Configs of older versions have `icon_colors` instead of `icons`: false meant monochrome.
        if let Ok(t) = text.parse::<toml::Table>() {
            if !t.contains_key("icons") && t.get("icon_colors").and_then(|v| v.as_bool()) == Some(false) {
                c.icons = IconStyle::Monochrome;
            }
        }
        // `envelope = "off"` of older versions: the level meter is hidden now.
        if c.envelope == Envelope::Off {
            c.envelope = Envelope::Rms;
            c.show_level_meter = false;
        }
        let has_order = text.parse::<toml::Table>().is_ok_and(|t| t.contains_key("pane_order"));
        c.migrate_pane_order(has_order);
        if !(c.show_spectrogram || c.show_level_meter || c.show_waveform) {
            c.show_spectrogram = true;
        }
        for (f, d) in [(&mut c.meter_fraction, 0.15), (&mut c.waveform_fraction, 0.20)] {
            *f = if f.is_finite() { f.clamp(0.05, 0.6) } else { d };
        }
        c.fft_window_ms = nearest_fft_window(c.fft_window_ms);
        c.ui_scale = ((c.ui_scale + 5) / 10 * 10).clamp(80, 150);
        c.freq_zoom = c.freq_zoom.clamp(0, 10);
        c.freq_scroll = if c.freq_scroll.is_finite() { c.freq_scroll.clamp(0.0, 1.0) } else { 0.0 };
        for (s, d) in c.move_steps.iter_mut().zip(DEFAULT_MOVE_STEPS) {
            if !(s.is_finite() && *s > 0.0) {
                *s = d;
            }
        }
        c.play_seconds = if c.play_seconds.is_finite() { c.play_seconds.clamp(0.5, 60.0) } else { crate::playback::DEFAULT_SECONDS };
        for (v, d) in [(&mut c.video_width, 640.0), (&mut c.video_height, 360.0)] {
            *v = if v.is_finite() { v.clamp(160.0, 8000.0) } else { d };
        }
        if !(c.video_x.is_some_and(f32::is_finite) && c.video_y.is_some_and(f32::is_finite)) {
            (c.video_x, c.video_y) = (None, None);
        }
        c.play_volume_db = if c.play_volume_db.is_finite() { c.play_volume_db.clamp(-40.0, 0.0) } else { 0.0 };
        let d = Self::default();
        c.export_wav_bits = if [16, 24, 32].contains(&c.export_wav_bits) { c.export_wav_bits } else { d.export_wav_bits };
        c.export_flac_bits = if [16, 24].contains(&c.export_flac_bits) { c.export_flac_bits } else { d.export_flac_bits };
        c.export_flac_level = c.export_flac_level.min(12);
        c.export_dialnorm = c.export_dialnorm.clamp(-31, -1);
        // Bitrates are matched to the channel count when the export window opens; 0 is the default.
        for b in [&mut c.export_ac3_bitrate, &mut c.export_eac3_bitrate, &mut c.export_aac_bitrate, &mut c.export_opus_bitrate] {
            if *b > 6144 {
                *b = 0;
            }
        }
        let clamp64 = |v: f64, lo: f64, hi: f64, default: f64| if v.is_finite() { v.clamp(lo, hi) } else { default };
        // Up to 0.20.0 the peak target was -1 by default and the config has `export_true_peak`.
        let had_true_peak = text.parse::<toml::Table>().is_ok_and(|t| t.contains_key("export_true_peak"));
        c.migrate_peak_target(had_true_peak);
        c.export_peak_db = clamp64(c.export_peak_db, -20.0, 0.0, d.export_peak_db);
        c.export_lufs = clamp64(c.export_lufs, -40.0, -5.0, d.export_lufs);
        c.export_tp_ceiling = clamp64(c.export_tp_ceiling, -10.0, 0.0, d.export_tp_ceiling);
        let clamp = |v: f32, lo: f32, hi: f32, default: f32| if v.is_finite() { v.clamp(lo, hi) } else { default };
        // Up to 0.15.0 the fades were 5 ms by default; the config has no `gap_repeat_crossfade_ms` then.
        let has_repeat_crossfade = text.parse::<toml::Table>().is_ok_and(|t| t.contains_key("gap_repeat_crossfade_ms"));
        c.migrate_gap_fades(has_repeat_crossfade);
        c.gap_fade_ms = clamp(c.gap_fade_ms, 0.0, 500.0, d.gap_fade_ms);
        c.gap_crossfade_ms = clamp(c.gap_crossfade_ms, 0.0, 2000.0, d.gap_crossfade_ms);
        c.gap_repeat_crossfade_ms = clamp(c.gap_repeat_crossfade_ms, 0.0, 2000.0, d.gap_repeat_crossfade_ms);
        c.gap_repeats = c.gap_repeats.clamp(1, crate::cut::MAX_REPEATS);
        if let Some(l) = &mut c.gap_last {
            l.repeats = l.repeats.clamp(1, crate::cut::MAX_REPEATS);
            l.fade_ms = clamp(l.fade_ms, 0.0, 500.0, d.gap_fade_ms);
            l.crossfade_ms = clamp(l.crossfade_ms, 0.0, 2000.0, d.gap_crossfade_ms);
            l.repeat_crossfade_ms = clamp(l.repeat_crossfade_ms, 0.0, 2000.0, d.gap_repeat_crossfade_ms);
        }
        Ok(c)
    }

    pub fn load() -> Self {
        Self::load_checked().0
    }

    /// Like `load`, also telling about a file that could not be read (the defaults are used then).
    pub fn load_checked() -> (Self, Option<Broken>) {
        let Some(path) = path() else {
            return (Self::default(), None);
        };
        if let Ok(exe) = std::env::current_exe() {
            take_over(&exe.with_file_name("config.toml"), &path);
        }
        Self::load_from(&path)
    }

    fn load_from(path: &Path) -> (Self, Option<Broken>) {
        let text = match std::fs::read(path) {
            Ok(bytes) => String::from_utf8(bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => Err(e.to_string()),
        };
        match text.and_then(|t| Self::parse(&t).map_err(|e| e.message().to_owned())) {
            Ok(config) => (config, None),
            Err(error) => {
                eprintln!("config.toml: {error}; using defaults");
                let kept = std::fs::copy(path, path.with_file_name("config.toml.bak")).is_ok();
                (Self::default(), Some(Broken { error, kept }))
            }
        }
    }

    /// The settings the menu shows and edits (options 1 to 3).
    pub fn gap_menu_fill(&self) -> crate::cut::GapFill {
        use crate::cut::GapMode;
        crate::cut::GapFill {
            mode: match self.gap_default {
                GapDefault::Repeat => GapMode::Repeat,
                GapDefault::Silence => GapMode::Silence,
                GapDefault::Original => GapMode::Original,
                GapDefault::Last => self.gap_menu_mode,
            },
            fade: self.gap_fade_ms as f64 / 1000.0,
            crossfade: self.gap_crossfade_ms as f64 / 1000.0,
            repeat_crossfade: self.gap_repeat_crossfade_ms as f64 / 1000.0,
            repeats: self.gap_repeats.clamp(1, crate::cut::MAX_REPEATS),
        }
    }

    /// Makes `fill` the menu settings and its mode the default of new gaps (options 1 to 3).
    pub fn set_gap_menu_fill(&mut self, fill: &crate::cut::GapFill) {
        use crate::cut::GapMode;
        self.gap_default = match fill.mode {
            GapMode::Repeat => GapDefault::Repeat,
            GapMode::Silence => GapDefault::Silence,
            GapMode::Original => GapDefault::Original,
        };
        self.gap_menu_mode = fill.mode;
        self.gap_fade_ms = (fill.fade * 1000.0) as f32;
        self.gap_crossfade_ms = (fill.crossfade * 1000.0) as f32;
        self.gap_repeat_crossfade_ms = (fill.repeat_crossfade * 1000.0) as f32;
        self.gap_repeats = fill.repeats.clamp(1, crate::cut::MAX_REPEATS);
    }

    /// What a new cut gets.
    pub fn new_gap_fill(&self) -> crate::cut::GapFill {
        match (self.gap_default, self.gap_last) {
            (GapDefault::Last, Some(l)) => l.fill(),
            _ => self.gap_menu_fill(),
        }
    }

    /// Remembers the settings of the gap created or edited last.
    pub fn remember_gap(&mut self, fill: &crate::cut::GapFill) {
        self.gap_last = Some(GapLast {
            mode: fill.mode,
            fade_ms: (fill.fade * 1000.0) as f32,
            crossfade_ms: (fill.crossfade * 1000.0) as f32,
            repeat_crossfade_ms: (fill.repeat_crossfade * 1000.0) as f32,
            repeats: fill.repeats.clamp(1, crate::cut::MAX_REPEATS),
        });
    }

    /// One line describing the remembered settings.
    pub fn gap_last_summary(&self) -> String {
        use crate::cut::GapMode;
        match self.gap_last {
            None => tr("nothing yet").into(),
            Some(l) => match l.mode {
                GapMode::Repeat if l.repeats > 1 => trf!("repeat ×{count}, crossfade {ms} ms", count = l.repeats, ms = l.repeat_crossfade_ms),
                GapMode::Repeat => trf!("repeat, crossfade {ms} ms", ms = l.repeat_crossfade_ms),
                GapMode::Silence => trf!("silence, fade {ms} ms", ms = l.fade_ms),
                GapMode::Original => trf!("fill from original, crossfade {ms} ms", ms = l.crossfade_ms),
            },
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = path().ok_or(tr("cannot find the program folder"))?;
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts_without_a_language_fall_back_to_inter() {
        use FontChoice::{Egui, Fira, Geist, InterJetBrains, Plex, System};
        for (font, lang, supported) in [
            (Plex, Lang::Hu, true),
            (Plex, Lang::Ru, false),
            (Geist, Lang::Vi, false),
            (Fira, Lang::Uk, false),
            (Fira, Lang::Ja, false),
            (Egui, Lang::Ru, true),
            (Egui, Lang::Vi, false),
            (Egui, Lang::ZhHant, false),
            (System, Lang::Ko, true),
        ] {
            assert_eq!(font.supports(lang), supported, "{font:?} {lang:?}");
            assert_eq!(font.effective(lang), if supported { font } else { InterJetBrains }, "{font:?} {lang:?}");
        }
        assert!(Lang::ALL.into_iter().all(|lang| InterJetBrains.supports(lang)));
    }

    #[test]
    fn fft_window_maps_to_nearest_choice() {
        for ms in FFT_WINDOW_CHOICES {
            assert_eq!(nearest_fft_window(ms), ms);
        }
        for (old, new) in [(2.0, 10.0), (5.0, 10.0), (21.0, 20.0), (32.0, 30.0), (43.0, 40.0), (64.0, 60.0), (85.0, 80.0), (128.0, 120.0)] {
            assert_eq!(nearest_fft_window(old), new);
        }
        assert_eq!(nearest_fft_window(0.0), 10.0);
        assert_eq!(nearest_fft_window(1000.0), 120.0);
        assert_eq!(nearest_fft_window(f32::NAN), 40.0);
        assert_eq!(Config::default().fft_window_ms, 40.0);
    }

    #[test]
    fn video_settings_round_trip_and_defaults() {
        let d = Config::default();
        assert_eq!((d.video_player, d.video_decoding, d.mpv_path.as_str()), (VideoPlayer::Mpv, VideoDecoding::Gpu, ""));
        let c = Config { video_player: VideoPlayer::Builtin, video_decoding: VideoDecoding::Cpu, mpv_path: "/opt/mpv".into(), ..Config::default() };
        let text = toml::to_string_pretty(&c).unwrap();
        assert!(text.contains("video_player = \"builtin\"") && text.contains("video_decoding = \"cpu\"") && text.contains("mpv_path = \"/opt/mpv\""));
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), c);
        // Missing keys (older configs) give the defaults.
        let old: Config = toml::from_str("video_preview = true").unwrap();
        assert_eq!((old.video_player, old.video_decoding), (VideoPlayer::Mpv, VideoDecoding::Gpu));
    }

    #[test]
    fn language_round_trip_and_default() {
        assert_eq!(toml::from_str::<Config>("").unwrap().language, Lang::En);
        for language in Lang::ALL {
            let c = Config { language, ..Config::default() };
            let text = toml::to_string_pretty(&c).unwrap();
            assert!(text.contains(&format!("language = \"{}\"", language.code())));
            assert_eq!(toml::from_str::<Config>(&text).unwrap(), c);
        }
    }

    #[test]
    fn old_cut_at_key_becomes_action_at() {
        assert_eq!(Config::default().action_at, ActionAt::Click);
        let old: Config = toml::from_str("cut_at = \"position\"").unwrap();
        assert_eq!(old.action_at, ActionAt::Position);
        let new: Config = toml::from_str("action_at = \"position\"").unwrap();
        assert_eq!(new.action_at, ActionAt::Position);
        let mouse: Config = toml::from_str("action_at = \"mouse\"").unwrap();
        assert_eq!(mouse.action_at, ActionAt::Mouse);
        let text = toml::to_string_pretty(&old).unwrap();
        assert!(text.contains("action_at = \"position\"") && !text.contains("cut_at"));
        assert_eq!(Config::default().search_window_columns, 512);
    }

    #[test]
    fn rgb_round_trip_and_invalid() {
        for c in [[0, 0, 0], [255, 255, 255], [242, 204, 0], [1, 2, 3]] {
            let text: String = Rgb(c).into();
            assert_eq!(Rgb::try_from(text).unwrap(), Rgb(c));
        }
        assert_eq!(Rgb::try_from("#F2CC00".to_string()).unwrap(), Rgb([242, 204, 0]));
        for bad in ["", "#", "f2cc00", "#f2cc0", "#f2cc000", "#gg0000", "#f2cc0\u{e9}", "#\u{e9}\u{e9}\u{e9}", "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}", "#+1+2+3"] {
            assert!(Rgb::try_from(bad.to_string()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn custom_colours_survive_other_scheme() {
        let c = Config {
            color_scheme: ColorScheme::Hdsync,
            custom_original: Rgb([1, 2, 3]),
            custom_overlap: Rgb([4, 5, 6]),
            custom_second: Rgb([250, 251, 252]),
            ..Config::default()
        };
        let text = toml::to_string_pretty(&c).unwrap();
        assert!(text.contains("custom_original = \"#010203\""));
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back, c);
        for s in [ColorScheme::HdaudioTools, ColorScheme::HdaudioToolsImproved, ColorScheme::Custom] {
            let c = Config { color_scheme: s, ..Config::default() };
            assert_eq!(toml::from_str::<Config>(&toml::to_string_pretty(&c).unwrap()).unwrap().color_scheme, s);
        }
    }

    #[test]
    fn old_config_gets_default_custom_colours() {
        let c: Config = toml::from_str("color_scheme = \"hdsync\"\nzoom = 2\n").unwrap();
        assert_eq!(c.custom_original, Rgb([255, 0, 0]));
        assert_eq!(c.custom_overlap, Rgb([242, 204, 0]));
        assert_eq!(c.custom_second, Rgb([0, 255, 0]));
        assert_eq!(c.color_scheme, ColorScheme::Hdsync);
    }

    #[test]
    fn removed_keys_are_ignored() {
        let c: Config = toml::from_str("decode_mode = \"on-demand\"\nupfront_rate = 32000\nfill_downmix = \"dolby\"\nnormalize = \"peak\"\nnormalize_peak_db = -3.0\nnormalize_lufs = -20.0\nexport_true_peak = true\nwaveform_flip = true\nui_scale = 120").unwrap();
        assert_eq!(c.ui_scale, 120);
    }

    #[test]
    fn export_settings_have_defaults() {
        let c: Config = toml::from_str("export_format = \"opus\"\nexport_opus_bitrate = 192").unwrap();
        assert_eq!((c.export_format, c.export_opus_bitrate, c.export_wav_bits, c.export_normalize), (ExportFormat::Opus, 192, 24, Normalize::Off));
        assert_eq!((c.export_dialnorm, c.export_peak_db, c.export_tp_ceiling), (-31, -3.0, -1.0));
    }

    #[test]
    fn old_peak_target_becomes_minus_three() {
        let load = |t: &str| {
            let mut c: Config = toml::from_str(t).unwrap();
            c.migrate_peak_target(t.contains("export_true_peak"));
            c.export_peak_db
        };
        // Written by 0.20.0 or older: the old default moves, another value stays.
        assert_eq!(load("export_true_peak = true\nexport_peak_db = -1.0"), -3.0);
        assert_eq!(load("export_true_peak = false\nexport_peak_db = -2.0"), -2.0);
        // A config of this version has no such key: -1 is a choice.
        assert_eq!(load("export_peak_db = -1.0"), -1.0);
    }

    #[test]
    fn removed_gap_level_is_ignored() {
        let c: Config = toml::from_str("gap_fill_level_db = 6.0\n[gap_last]\nmode = \"original\"\nfade_ms = 10.0\ncrossfade_ms = 200.0\nlevel_db = -3.0").unwrap();
        assert_eq!(c.gap_last_summary(), "fill from original, crossfade 200 ms");
    }

    #[test]
    fn gap_default_and_last() {
        use crate::cut::{GapFill, GapMode};
        let c: Config = toml::from_str("gap_mode = \"original\"\ngap_default = \"last\"").unwrap();
        assert_eq!(c.new_gap_fill(), Config::default().gap_menu_fill());
        let mut c = c;
        let f = GapFill { mode: GapMode::Original, fade: 0.01, crossfade: 0.3, repeat_crossfade: 0.02, repeats: 2 };
        c.remember_gap(&f);
        let mut c: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert_eq!(c.gap_default, GapDefault::Last);
        assert_eq!(c.new_gap_fill().mode, GapMode::Original);
        assert_eq!(c.gap_last_summary(), "fill from original, crossfade 300 ms");
        assert_eq!(c.new_gap_fill().repeat_crossfade, 0.02);
        c.remember_gap(&GapFill { mode: GapMode::Repeat, ..f });
        assert_eq!(c.gap_last_summary(), "repeat ×2, crossfade 20 ms");
        assert_eq!(c.new_gap_fill().repeats, 2);
        c.remember_gap(&GapFill { mode: GapMode::Repeat, repeats: 1, ..f });
        assert_eq!(c.gap_last_summary(), "repeat, crossfade 20 ms");
        c.gap_default = GapDefault::Repeat;
        assert_eq!(c.new_gap_fill().mode, GapMode::Repeat);
    }

    #[test]
    fn gap_repeats_round_trip_default_and_clamp() {
        use crate::cut::{GapFill, GapMode};
        assert_eq!(Config::default().gap_repeats, 1);
        // Missing keys (older configs): 1.
        let c: Config = toml::from_str("[gap_last]\nmode = \"repeat\"\nfade_ms = 10.0\ncrossfade_ms = 200.0").unwrap();
        assert_eq!((c.gap_repeats, c.gap_last.unwrap().repeats), (1, 1));
        // Round trip through the menu fill and the remembered gap.
        let mut c = Config::default();
        let f = GapFill { mode: GapMode::Repeat, repeats: 7, ..GapFill::default() };
        c.set_gap_menu_fill(&f);
        c.remember_gap(&f);
        let c: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert_eq!((c.gap_repeats, c.gap_last.unwrap().repeats), (7, 7));
        assert_eq!(c.gap_menu_fill().repeats, 7);
        assert_eq!(c.new_gap_fill().repeats, 7);
        // Out-of-range values are clamped when used.
        let c: Config = toml::from_str("gap_repeats = 0").unwrap();
        assert_eq!(c.gap_menu_fill().repeats, 1);
        let c: Config = toml::from_str("gap_repeats = 5000").unwrap();
        assert_eq!(c.gap_menu_fill().repeats, 100);
    }

    #[test]
    fn old_five_ms_gap_fades_become_ten() {
        let load = |t: &str| {
            let mut c: Config = toml::from_str(t).unwrap();
            c.migrate_gap_fades(t.contains("gap_repeat_crossfade_ms"));
            c
        };
        let last = |f: f32| format!("[gap_last]\nmode = \"silence\"\nfade_ms = {f:?}\ncrossfade_ms = 200.0\n");
        // Written by 0.15.0 or older: no key.
        assert_eq!(load("gap_fade_ms = 5.0").gap_fade_ms, 10.0);
        assert_eq!(load("gap_fade_ms = 7.0").gap_fade_ms, 7.0);
        assert_eq!(load("").gap_fade_ms, 10.0);
        let c = load(&format!("gap_fade_ms = 5.0\n{}", last(5.0)));
        let l = c.gap_last.unwrap();
        assert_eq!((l.fade_ms, l.repeat_crossfade_ms), (10.0, 10.0));
        assert_eq!(load(&format!("gap_fade_ms = 7.0\n{}", last(7.0))).gap_last.unwrap().fade_ms, 7.0);
        // The key exists: 5 ms is a choice.
        let c = load(&format!("gap_fade_ms = 5.0\ngap_repeat_crossfade_ms = 10.0\n{}", last(5.0)));
        assert_eq!((c.gap_fade_ms, c.gap_last.unwrap().fade_ms), (5.0, 5.0));
        // gap_last with its own repeat crossfade.
        let c = load("gap_repeat_crossfade_ms = 3.0\n[gap_last]\nmode = \"repeat\"\nfade_ms = 5.0\ncrossfade_ms = 200.0\nrepeat_crossfade_ms = 30.0");
        assert_eq!(c.gap_last_summary(), "repeat, crossfade 30 ms");
        assert_eq!((c.gap_repeat_crossfade_ms, c.gap_last.unwrap().fade_ms), (3.0, 5.0));
        assert_eq!(Config::default().gap_menu_fill().repeat_crossfade, 0.010);
    }

    #[test]
    fn pane_order_migration_and_validation() {
        let load = |t: &str| {
            let mut c: Config = toml::from_str(t).unwrap();
            c.migrate_pane_order(t.contains("pane_order"));
            c.pane_order_indices()
        };
        assert_eq!(load(""), [0, 1, 2]);
        assert_eq!(load("meter_on_top = true"), [1, 0, 2]);
        assert_eq!(load("meter_on_top = false"), [0, 1, 2]);
        assert_eq!(load("pane_order = [\"waveform\", \"spectrogram\", \"level_meter\"]"), [2, 0, 1]);
        assert_eq!(load("meter_on_top = true\npane_order = [\"waveform\", \"waveform\", \"level_meter\"]"), [0, 1, 2]);
        assert_eq!(load("pane_order = [\"waveform\"]"), [0, 1, 2]);
        let mut c = Config::default();
        c.set_pane_order([1, 2, 0]);
        let text = toml::to_string_pretty(&c).unwrap();
        assert!(!text.contains("meter_on_top"));
        assert_eq!(toml::from_str::<Config>(&text).unwrap().pane_order_indices(), [1, 2, 0]);
    }

    #[test]
    fn inside_a_bundle_the_config_is_outside_it() {
        let exe = Path::new("/Applications/hdsync.app/Contents/MacOS/hdsync");
        let home = Some(Path::new("/Users/a"));
        assert_eq!(path_for(true, exe, home), Some(PathBuf::from("/Users/a/Library/Application Support/hdsync/config.toml")));
        assert_eq!(path_for(false, exe, home), Some(exe.with_file_name("config.toml")));
        assert_eq!(path_for(true, Path::new("/opt/hdsync"), home), Some(PathBuf::from("/opt/config.toml")));
    }

    #[test]
    fn a_broken_file_is_kept_and_an_old_one_taken_over() {
        let dir = std::env::temp_dir().join(format!("hdsync-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new) = (dir.join("old.toml"), dir.join("new/config.toml"));
        std::fs::write(&old, "ui_scale = 120").unwrap();
        take_over(&old, &new);
        assert_eq!(Config::load_from(&new).0.ui_scale, 120);
        std::fs::write(&new, "ui_scale = ").unwrap();
        take_over(&old, &new);
        let (config, broken) = Config::load_from(&new);
        assert_eq!(config, Config::default());
        assert!(broken.is_some_and(|b| b.kept));
        assert_eq!(std::fs::read_to_string(new.with_file_name("config.toml.bak")).unwrap(), "ui_scale = ");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_that_is_not_utf8_is_kept_and_a_missing_one_is_silent() {
        let dir = std::env::temp_dir().join(format!("hdsync-config-utf8-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let (config, broken) = Config::load_from(&path);
        assert_eq!(config, Config::default());
        assert!(broken.is_none());
        let bytes = b"ui_scale = 120\n# \xff\n";
        std::fs::write(&path, bytes).unwrap();
        let (config, broken) = Config::load_from(&path);
        assert_eq!(config, Config::default());
        assert!(broken.is_some_and(|b| b.kept));
        assert_eq!(std::fs::read(path.with_file_name("config.toml.bak")).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(dir);
    }
}
