//! `config.toml`, stored next to the executable.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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
    pub fn label(self) -> &'static str {
        match self {
            Self::Fira => "Fira Sans + Fira Code",
            Self::Plex => "IBM Plex Sans + IBM Plex Mono",
            Self::InterJetBrains => "Inter + JetBrains Mono",
            Self::Geist => "Geist + Geist Mono",
            Self::Egui => "egui default",
            Self::System => "System default",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DecodeMode {
    /// Decode a mono mixdown (see `upfront_rate`) of the whole file once, cached in the temp folder.
    Upfront,
    /// Ask ffmpeg for small pieces of the file as they are needed.
    OnDemand,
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
            Self::Resample => "Resample",
            Self::TimeStretch => "Time-stretch",
            Self::Untouched => "Untouched",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Envelope {
    Off,
    Rms,
    Peak,
}

impl Envelope {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Rms,
            Self::Rms => Self::Peak,
            Self::Peak => Self::Off,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Rms => "RMS level",
            Self::Peak => "Peak level",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Normalize {
    Off,
    /// Bring each track's peak to `normalize_peak_db`.
    Peak,
    /// Bring each track's integrated loudness to `normalize_lufs`.
    Lufs,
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
    Pitchcompare,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: Theme,
    /// UI scaling in percent: 80 to 150 in steps of 10.
    pub ui_scale: u32,
    pub font: FontChoice,
    pub decode_mode: DecodeMode,
    /// Sample rate of the upfront mixdown: 16000, 32000 or 48000 (anything else falls back to 16000).
    pub upfront_rate: u32,
    pub stretch_mode: StretchMode,
    /// Frame rate the second track was made for, e.g. "25".
    pub input_fps: String,
    /// Frame rate to compare against, e.g. "24000/1001".
    pub output_fps: String,
    /// Each column is 10 ms * 2^-zoom.
    pub zoom: i32,
    /// Average spectrogram brightness (compare2 default: 32).
    pub brightness: f32,
    pub envelope: Envelope,
    /// Scale each track's level meter to the same peak or loudness (upfront decoding only).
    pub normalize: Normalize,
    /// Peak target in dB, -20..=0.
    pub normalize_peak_db: f32,
    /// Loudness target in LUFS, -40..=-5.
    pub normalize_lufs: f32,
    /// Colours of the two tracks in the comparison: `hdaudio-tools`, `hdaudio-tools-improved`, `pitchcompare` or `custom`.
    pub color_scheme: ColorScheme,
    /// Custom scheme: track 1 colour.
    pub custom_original: Rgb,
    /// Custom scheme: colour where both tracks match.
    pub custom_overlap: Rgb,
    /// Custom scheme: track 2 colour.
    pub custom_second: Rgb,
    pub log_frequency: bool,
    pub max_frequency: u32,
    /// Vertical zoom step, 0..=10; the visible span is 2^(-freq_zoom/2) of the axis.
    pub freq_zoom: i32,
    /// Position of the visible frequency window as a fraction of the scrollable range, 0..=1 (0 = low end).
    pub freq_scroll: f64,
    pub fft_window_ms: f32,
    /// Draw the menu and button icons in colour (false: in the text colour).
    pub icon_colors: bool,
    /// Draw the position line at the centre of the comparison area.
    pub show_position_line: bool,
    /// Draw the two dashed lines marking the range searched by the S key.
    pub show_search_range: bool,
    /// Fraction of the picture height used by the level meter (0.05 to 0.6).
    pub meter_fraction: f32,
    /// Low frequencies at the top of the spectrogram (default: false; compare2 draws them at the top).
    pub low_frequencies_at_top: bool,
    /// Level meter bars grow downward from the top edge (compare2 default: false).
    pub meter_grows_down: bool,
    /// Level meter above the spectrogram instead of below (compare2 default: false).
    pub meter_on_top: bool,
    /// Path to ffmpeg. Empty: look next to the program, then in PATH.
    pub ffmpeg_path: String,
    pub last_dir: String,
    pub window_width: f32,
    pub window_height: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            ui_scale: 100,
            font: FontChoice::InterJetBrains,
            decode_mode: DecodeMode::Upfront,
            upfront_rate: 16_000,
            stretch_mode: StretchMode::Resample,
            input_fps: "25".into(),
            output_fps: "24000/1001".into(),
            zoom: 0,
            brightness: 32.0,
            envelope: Envelope::Rms,
            normalize: Normalize::Off,
            normalize_peak_db: 0.0,
            normalize_lufs: -23.0,
            color_scheme: ColorScheme::HdaudioTools,
            custom_original: Rgb([255, 0, 0]),
            custom_overlap: Rgb([242, 204, 0]),
            custom_second: Rgb([0, 255, 0]),
            log_frequency: false,
            max_frequency: 8000,
            freq_zoom: 0,
            freq_scroll: 0.0,
            fft_window_ms: 43.0,
            icon_colors: true,
            show_position_line: true,
            show_search_range: true,
            meter_fraction: 0.15,
            low_frequencies_at_top: false,
            meter_grows_down: false,
            meter_on_top: false,
            ffmpeg_path: String::new(),
            last_dir: String::new(),
            window_width: 1400.0,
            window_height: 820.0,
        }
    }
}

pub fn path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("config.toml"))
}

impl Config {
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str::<Self>(&text)
                .map(|mut c| {
                    if ![16_000, 32_000, 48_000].contains(&c.upfront_rate) {
                        c.upfront_rate = 16_000;
                    }
                    c.ui_scale = ((c.ui_scale + 5) / 10 * 10).clamp(80, 150);
                    c.freq_zoom = c.freq_zoom.clamp(0, 10);
                    c.freq_scroll = if c.freq_scroll.is_finite() { c.freq_scroll.clamp(0.0, 1.0) } else { 0.0 };
                    c.normalize_peak_db = if c.normalize_peak_db.is_finite() { c.normalize_peak_db.clamp(-20.0, 0.0) } else { 0.0 };
                    c.normalize_lufs = if c.normalize_lufs.is_finite() { c.normalize_lufs.clamp(-40.0, -5.0) } else { -23.0 };
                    c
                })
                .unwrap_or_else(|e| {
                    eprintln!("config.toml: {e}; using defaults");
                    Self::default()
                }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = path().ok_or("cannot find the program folder")?;
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            color_scheme: ColorScheme::Pitchcompare,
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
        let c: Config = toml::from_str("color_scheme = \"pitchcompare\"\nzoom = 2\n").unwrap();
        assert_eq!(c.custom_original, Rgb([255, 0, 0]));
        assert_eq!(c.custom_overlap, Rgb([242, 204, 0]));
        assert_eq!(c.custom_second, Rgb([0, 255, 0]));
        assert_eq!(c.color_scheme, ColorScheme::Pitchcompare);
    }
}
