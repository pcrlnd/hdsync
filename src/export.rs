//! Export: decodes the second track at full quality with ffmpeg, stretches it
//! with sox (`speed` for Resample, `tempo` for Time-stretch, nothing for
//! Untouched, and `pitch` for the pitch setting in Resample and Untouched), applies the segments (to every channel) and encodes the result with ffmpeg (WAV, FLAC, AC-3,
//! E-AC-3, AAC or Opus, see `Settings`). With normalization the pipeline runs twice: the first pass only
//! measures (nothing is written), the second applies one constant gain to the samples while encoding.

use crate::config::{Config, ExportFormat, Normalize, StretchMode};
use crate::cut::{self, Edit, Progress};
use crate::ffmpeg::{self, AudioStream, Tools};
use crate::i18n::{tr, trf};
use crate::source::SampleSource;
use crossbeam_channel::Receiver;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Stdio};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;

/// How the original's channels are brought to the second track's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FillDownmix {
    /// ffmpeg's own conversion (`-ac N`, normalized).
    Ffmpeg,
    /// Dolby Lo/Ro coefficients (see `dolby_pan`).
    Dolby,
}

/// The export window's settings (remembered in `config.toml`, see `Config::export_*`).
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub format: ExportFormat,
    pub wav_bits: u32,
    pub flac_bits: u32,
    pub flac_level: u32,
    /// kb/s for the whole stream; 0: the default for the channel count.
    pub ac3_bitrate: u32,
    pub eac3_bitrate: u32,
    pub aac_bitrate: u32,
    pub opus_bitrate: u32,
    pub dialnorm: i32,
    pub normalize: Normalize,
    pub peak_db: f64,
    pub lufs: f64,
    /// Loudness normalization: the true peak may not get above this many dBTP.
    pub tp_ceiling: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self::from_config(&Config::default())
    }
}

impl Settings {
    /// Whether samples above full scale are really clipped in the file: only for the integer formats (16/24-bit
    /// WAV, FLAC). 32-bit float WAV keeps values over 1.0 (nothing is clipped); the lossy formats (AC-3, E-AC-3,
    /// AAC, Opus) are clipped when the file is decoded.
    pub fn clips(&self) -> bool {
        match self.format {
            ExportFormat::Wav => self.wav_bits != 32,
            ExportFormat::Flac => true,
            _ => false,
        }
    }

    pub fn from_config(c: &Config) -> Self {
        Self {
            format: c.export_format,
            wav_bits: c.export_wav_bits,
            flac_bits: c.export_flac_bits,
            flac_level: c.export_flac_level,
            ac3_bitrate: c.export_ac3_bitrate,
            eac3_bitrate: c.export_eac3_bitrate,
            aac_bitrate: c.export_aac_bitrate,
            opus_bitrate: c.export_opus_bitrate,
            dialnorm: c.export_dialnorm,
            normalize: c.export_normalize,
            peak_db: c.export_peak_db,
            lufs: c.export_lufs,
            tp_ceiling: c.export_tp_ceiling,
        }
    }

    pub fn store(&self, c: &mut Config) {
        c.export_format = self.format;
        c.export_wav_bits = self.wav_bits;
        c.export_flac_bits = self.flac_bits;
        c.export_flac_level = self.flac_level;
        c.export_ac3_bitrate = self.ac3_bitrate;
        c.export_eac3_bitrate = self.eac3_bitrate;
        c.export_aac_bitrate = self.aac_bitrate;
        c.export_opus_bitrate = self.opus_bitrate;
        c.export_dialnorm = self.dialnorm;
        c.export_normalize = self.normalize;
        c.export_peak_db = self.peak_db;
        c.export_lufs = self.lufs;
        c.export_tp_ceiling = self.tp_ceiling;
    }

    /// Fits the settings to the second track: a format it cannot use becomes WAV, every bitrate becomes a valid one
    /// for its channel count (0: the default), the other values are clamped.
    pub fn fit(&mut self, channels: usize, layout: &str, rate: u32) {
        if self.format.unavailable(channels, layout, rate).is_some() {
            self.format = ExportFormat::Wav;
        }
        for f in [ExportFormat::Ac3, ExportFormat::Eac3, ExportFormat::Aac, ExportFormat::Opus] {
            let b = self.bitrate_mut(f).unwrap();
            *b = f.fit_bitrate(*b, channels);
        }
        if ![16, 24, 32].contains(&self.wav_bits) {
            self.wav_bits = 24;
        }
        if ![16, 24].contains(&self.flac_bits) {
            self.flac_bits = 24;
        }
        self.flac_level = self.flac_level.min(12);
        self.dialnorm = self.dialnorm.clamp(-31, -1);
        let clamp = |v: f64, lo: f64, hi: f64| if v.is_finite() { v.clamp(lo, hi) } else { hi };
        self.peak_db = clamp(self.peak_db, -20.0, 0.0);
        self.lufs = clamp(self.lufs, -40.0, -5.0);
        self.tp_ceiling = clamp(self.tp_ceiling, -10.0, 0.0);
    }

    /// The bitrate setting of a format that has one.
    pub fn bitrate_mut(&mut self, f: ExportFormat) -> Option<&mut u32> {
        match f {
            ExportFormat::Ac3 => Some(&mut self.ac3_bitrate),
            ExportFormat::Eac3 => Some(&mut self.eac3_bitrate),
            ExportFormat::Aac => Some(&mut self.aac_bitrate),
            ExportFormat::Opus => Some(&mut self.opus_bitrate),
            _ => None,
        }
    }

    fn bitrate(&self, channels: usize) -> u32 {
        let (f, b) = match self.format {
            ExportFormat::Ac3 => (ExportFormat::Ac3, self.ac3_bitrate),
            ExportFormat::Eac3 => (ExportFormat::Eac3, self.eac3_bitrate),
            ExportFormat::Aac => (ExportFormat::Aac, self.aac_bitrate),
            _ => (ExportFormat::Opus, self.opus_bitrate),
        };
        f.fit_bitrate(b, channels)
    }

    /// Whether the export runs twice (measuring first).
    pub fn two_passes(&self) -> bool {
        self.normalize != Normalize::Off
    }
}

/// The layouts of ffmpeg's AC-3 and E-AC-3 encoders (others are silently mixed down by ffmpeg, so they are refused).
const AC3_LAYOUTS: [&str; 14] =
    ["mono", "stereo", "3.0(back)", "3.0", "quad(side)", "quad", "4.0", "5.0(side)", "5.0", "2.1", "3.1", "4.1", "5.1(side)", "5.1"];
const AC3_BITRATES: [u32; 19] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640];
const EAC3_BITRATES: [u32; 28] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640, 768, 896, 1024, 1280, 1536, 2048, 3072, 4096, 6144,
];
const AAC_BITRATES: [u32; 14] = [32, 48, 64, 96, 128, 160, 192, 256, 320, 384, 448, 512, 640, 768];
const OPUS_BITRATES: [u32; 15] = [24, 32, 48, 64, 96, 128, 160, 192, 256, 320, 384, 448, 512, 640, 768];

impl ExportFormat {
    pub const ALL: [ExportFormat; 6] = [Self::Wav, Self::Flac, Self::Ac3, Self::Eac3, Self::Aac, Self::Opus];

    pub fn label(self) -> &'static str {
        match self {
            Self::Wav => "WAV",
            Self::Flac => "FLAC",
            Self::Ac3 => "AC-3",
            Self::Eac3 => "E-AC-3",
            Self::Aac => "AAC",
            Self::Opus => "Opus",
        }
    }

    /// The extension of the output file.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
            Self::Aac => "m4a",
            Self::Opus => "opus",
        }
    }

    /// Why the format cannot be used for a track of `channels` channels of layout `layout` (empty: unknown), or None.
    pub fn unavailable(self, channels: usize, layout: &str, rate: u32) -> Option<String> {
        let _ = rate;
        match self {
            Self::Wav => None,
            Self::Flac | Self::Aac | Self::Opus if channels > 8 => {
                Some(trf!("{format} supports up to 8 channels, the second track has {channels}", format = self.label(), channels))
            }
            Self::Ac3 | Self::Eac3 if channels > 6 => Some(trf!(
                "{format} supports up to 5.1 (6 channels), the second track has {channels}; ffmpeg would silently mix it down",
                format = self.label(),
                channels,
            )),
            Self::Ac3 | Self::Eac3 if !layout.is_empty() && !AC3_LAYOUTS.contains(&layout) => {
                Some(trf!("{format} cannot encode the channel layout {layout}", format = self.label(), layout))
            }
            _ => None,
        }
    }

    /// The sample rate of the output for a second track at `rate`: AC-3 and E-AC-3 only do 32, 44.1 and 48 kHz,
    /// Opus 48 kHz, AAC up to 96 kHz.
    pub fn output_rate(self, rate: u32) -> u32 {
        match self {
            Self::Ac3 | Self::Eac3 if ![32000, 44100, 48000].contains(&rate) => 48000,
            Self::Opus => 48000,
            Self::Aac => rate.min(96000),
            _ => rate,
        }
    }

    /// A note for the window when the output has another sample rate than the second track.
    pub fn rate_note(self, rate: u32) -> Option<String> {
        let out = self.output_rate(rate);
        (out != rate).then(|| trf!("{rate} Hz is resampled to {khz} kHz ({format} only does {rates})", rate, khz = out as f64 / 1000.0, format = self.label(), rates = match self {
            Self::Opus => "48 kHz",
            Self::Aac => tr("up to 96 kHz"),
            _ => tr("32, 44.1 and 48 kHz"),
        }))
    }

    /// The valid bitrates in kb/s for `channels` channels (empty: no bitrate setting).
    pub fn bitrates(self, channels: usize) -> Vec<u32> {
        let ch = channels.max(1) as u32;
        match self {
            Self::Wav | Self::Flac => Vec::new(),
            // Five or more channels need at least 48 kb/s, four 40.
            Self::Ac3 | Self::Eac3 => {
                let min = if ch >= 5 { 48 } else if ch == 4 { 40 } else { 32 };
                let list: &[u32] = if self == Self::Ac3 { &AC3_BITRATES } else { &EAC3_BITRATES };
                list.iter().copied().filter(|&b| b >= min).collect()
            }
            Self::Aac => AAC_BITRATES.iter().copied().filter(|&b| b >= 24 * ch && b <= 192 * ch).collect(),
            Self::Opus => OPUS_BITRATES.iter().copied().filter(|&b| b >= 16 * ch && b <= 256 * ch).collect(),
        }
    }

    /// The default bitrate for `channels` channels (0: the format has none).
    pub fn default_bitrate(self, channels: usize) -> u32 {
        self.fit_bitrate(0, channels)
    }

    /// `wanted` (0: the default) moved to the nearest valid bitrate for `channels`; 0 for a format without bitrate.
    pub fn fit_bitrate(self, wanted: u32, channels: usize) -> u32 {
        let list = self.bitrates(channels);
        if list.is_empty() {
            return 0;
        }
        let wanted = if wanted == 0 { self.raw_default(channels) } else { wanted };
        list.iter().copied().min_by_key(|&b| b.abs_diff(wanted)).unwrap_or(0)
    }

    fn raw_default(self, channels: usize) -> u32 {
        match (self, channels) {
            (Self::Ac3, 1) => 192,
            (Self::Ac3, 2) => 448,
            (Self::Ac3, _) => 640,
            (Self::Eac3, 1) => 128,
            (Self::Eac3, 2) => 256,
            (Self::Eac3, 3 | 4) => 384,
            (Self::Eac3, _) => 1024,
            (Self::Aac, 1) => 128,
            (Self::Aac, 2) => 256,
            (Self::Aac, 3) => 320,
            (Self::Aac, 4) => 384,
            (Self::Aac, 5) => 512,
            (Self::Aac, 6) => 640,
            (Self::Aac, _) => 768,
            (Self::Opus, 1) => 96,
            (Self::Opus, 2) => 192,
            (Self::Opus, 3) => 256,
            (Self::Opus, 4) => 320,
            (Self::Opus, 5) => 384,
            (Self::Opus, 6) => 448,
            (Self::Opus, _) => 640,
            _ => 0,
        }
    }
}

/// The ffmpeg arguments (without the output file) that encode f32le from stdin as `channels` channels of layout
/// `layout` (empty: unknown) at `rate` as the settings say.
pub fn encoder_args(s: &Settings, channels: usize, layout: &str, rate: u32) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-v", "error", "-y", "-f", "f32le", "-ar"].map(String::from).into();
    a.push(rate.to_string());
    a.extend(["-ac".to_owned(), channels.to_string()]);
    if !layout.is_empty() {
        a.extend(["-ch_layout".to_owned(), layout.to_owned()]);
    }
    a.extend(["-i", "-"].map(String::from));
    let out_rate = s.format.output_rate(rate);
    if out_rate != rate {
        a.extend(["-ar".to_owned(), out_rate.to_string()]);
    }
    // Triangular dither when float goes to 16 bits.
    let dither = ["-af", "aresample=dither_method=triangular"].map(String::from);
    let kbps = format!("{}k", s.bitrate(channels));
    match s.format {
        ExportFormat::Wav => {
            match s.wav_bits {
                16 => {
                    a.extend(dither);
                    a.extend(["-c:a", "pcm_s16le"].map(String::from));
                }
                32 => a.extend(["-c:a", "pcm_f32le"].map(String::from)),
                _ => a.extend(["-c:a", "pcm_s24le"].map(String::from)),
            }
            // RF64 when it gets over 4 GB.
            a.extend(["-rf64", "auto", "-f", "wav"].map(String::from));
        }
        ExportFormat::Flac => {
            let fmt = if s.flac_bits == 16 {
                a.extend(dither);
                "s16"
            } else {
                "s32"
            };
            a.extend(["-c:a", "flac", "-sample_fmt", fmt, "-compression_level"].map(String::from));
            a.push(s.flac_level.min(12).to_string());
            a.extend(["-f", "flac"].map(String::from));
        }
        ExportFormat::Ac3 | ExportFormat::Eac3 => {
            let (codec, format) = if s.format == ExportFormat::Ac3 { ("ac3", "ac3") } else { ("eac3", "eac3") };
            a.extend(["-c:a", codec, "-b:a"].map(String::from));
            a.push(kbps);
            a.extend(["-dialnorm".to_owned(), s.dialnorm.clamp(-31, -1).to_string(), "-f".to_owned(), format.to_owned()]);
        }
        ExportFormat::Aac => {
            a.extend(["-c:a", "aac", "-b:a"].map(String::from));
            a.push(kbps);
            a.extend(["-f", "ipod"].map(String::from));
        }
        ExportFormat::Opus => {
            a.extend(["-c:a", "libopus", "-b:a"].map(String::from));
            a.push(kbps);
            a.extend(["-f", "opus"].map(String::from));
        }
    }
    a
}

/// The ffmpeg arguments of the measuring pass: f32le from stdin into ebur128 (BS.1770 weighting by the layout:
/// LFE excluded, surrounds weighted), with the summary (integrated loudness, sample and true peak) on stderr.
pub fn measure_args(channels: usize, layout: &str, rate: u32) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-nostats", "-v", "info", "-f", "f32le", "-ar"].map(String::from).into();
    a.push(rate.to_string());
    a.extend(["-ac".to_owned(), channels.to_string()]);
    if !layout.is_empty() {
        a.extend(["-ch_layout".to_owned(), layout.to_owned()]);
    }
    a.extend(["-i", "-", "-af", "ebur128=peak=true+sample:framelog=quiet", "-f", "null", "-"].map(String::from));
    a
}

/// What the measuring pass found (dB values; -inf for silence).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measurement {
    /// Integrated loudness in LUFS (ebur128 reports -70.0 for silence or for less than 400 ms).
    pub integrated: f64,
    pub sample_peak: f64,
    pub true_peak: f64,
}

/// Reads the summary ebur128 prints at the end (the last one in `text`). None: there is no summary.
pub fn parse_ebur128(text: &str) -> Option<Measurement> {
    let summary = &text[text.rfind("Summary:")?..];
    let (mut integrated, mut sample, mut truep) = (None, None, None);
    let mut section = "";
    for line in summary.lines().skip(1) {
        let t = line.trim();
        if t.ends_with(':') {
            section = t;
            continue;
        }
        let value = |key: &str| t.strip_prefix(key).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse::<f64>().ok());
        match section {
            "Integrated loudness:" => integrated = integrated.or(value("I:")),
            "Sample peak:" => sample = sample.or(value("Peak:")),
            "True peak:" => truep = truep.or(value("Peak:")),
            _ => {}
        }
    }
    Some(Measurement { integrated: integrated?, sample_peak: sample?, true_peak: truep? })
}

/// The gain of the normalization and what to tell the user about it.
#[derive(Clone, Debug, PartialEq)]
pub struct GainPlan {
    pub gain_db: f64,
    pub note: String,
}

/// Decides the constant gain from the measurement. Peak: target minus the measured sample peak. LUFS: target minus the
/// integrated loudness, lowered when the true peak would get above the ceiling (no limiter). Silence: no gain.
pub fn plan_gain(s: &Settings, m: &Measurement) -> GainPlan {
    let silent = |note: &str| GainPlan { gain_db: 0.0, note: note.to_owned() };
    let tenth = |v: f64| format!("{}", (v * 10.0).round() / 10.0);
    match s.normalize {
        Normalize::Off => GainPlan { gain_db: 0.0, note: String::new() },
        Normalize::Peak => {
            let peak = m.sample_peak;
            if !peak.is_finite() {
                return silent(tr("the audio is silent, not normalized"));
            }
            let gain = s.peak_db - peak;
            GainPlan { gain_db: gain, note: trf!("peak {peak} dBFS to {target} dBFS ({gain} dB)", peak = format!("{peak:.1}"), target = tenth(s.peak_db), gain = format!("{gain:+.1}")) }
        }
        Normalize::Lufs => {
            if !m.integrated.is_finite() || m.integrated <= -69.95 || !m.true_peak.is_finite() {
                return silent(tr("the audio is silent or too short to measure, not normalized"));
            }
            let mut gain = s.lufs - m.integrated;
            if m.true_peak + gain > s.tp_ceiling {
                gain = s.tp_ceiling - m.true_peak;
                return GainPlan {
                    gain_db: gain,
                    note: trf!(
                        "{loudness} LUFS, held back by the {ceiling} dBTP ceiling ({gain} dB)",
                        loudness = format!("{:.1}", m.integrated + gain),
                        ceiling = tenth(s.tp_ceiling),
                        gain = format!("{gain:+.1}"),
                    ),
                };
            }
            GainPlan { gain_db: gain, note: format!("{:.1} LUFS ({gain:+.1} dB)", s.lufs) }
        }
    }
}

/// Writer in front of the encoder: multiplies the little-endian f32 samples by a constant gain and remembers the
/// highest sample magnitude it saw (before the gain). It also counts the samples above full scale after the gain
/// (individual channel samples) and keeps their highest magnitude. Writes must be whole samples.
struct Tap<W: Write> {
    inner: W,
    gain: f32,
    peak: f32,
    /// Samples with a magnitude above 1.0 after the gain.
    over: u64,
    /// The highest sample magnitude after the gain.
    out_peak: f32,
    buf: Vec<u8>,
}

impl<W: Write> Write for Tap<W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() % 4 != 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, tr("partial sample")));
        }
        self.buf.clear();
        for c in data.chunks_exact(4) {
            let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            self.peak = self.peak.max(v.abs());
            let o = if self.gain == 1.0 { v } else { v * self.gain };
            self.out_peak = self.out_peak.max(o.abs());
            if o.abs() > 1.0 {
                self.over += 1;
            }
            self.buf.extend_from_slice(&o.to_le_bytes());
        }
        self.inner.write_all(&self.buf)?;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn to_db(x: f64) -> f64 {
    if x > 0.0 { 20.0 * x.log10() } else { f64::NEG_INFINITY }
}

/// The ffmpeg command that decodes the original (`stream` of `path`) to `channels` channels of layout `layout`
/// (empty: unknown) as 32-bit float on stdout, without compression. Shared by the export and the matched
/// mixdown of the original, so the two cannot differ. `rate` is the output sample rate (None: its own).
pub fn original_decode_command(
    tools: &Tools,
    path: &Path,
    stream: &AudioStream,
    channels: usize,
    layout: &str,
    downmix: FillDownmix,
    rate: Option<u32>,
) -> std::process::Command {
    let mut cmd = ffmpeg::command(&tools.ffmpeg);
    cmd.args(["-nostdin", "-hide_banner", "-v", "error", "-drc_scale", "0"]);
    cmd.arg("-i").arg(path);
    cmd.args(["-map", &format!("0:a:{}", stream.audio_index), "-vn", "-sn", "-dn"]);
    if let Some(rate) = rate {
        cmd.args(["-ar", &rate.to_string()]);
    }
    // Different channels than the second track: ffmpeg's conversion (-ac), or the Dolby matrix as a pan filter.
    let pan = if downmix == FillDownmix::Dolby && stream.channels as usize != channels {
        let pan = dolby_pan(&stream.layout, channels);
        if pan.is_none() {
            crate::console::log(format!(
                "no Dolby downmix from {} to {channels} channels, using ffmpeg's conversion for the original",
                if stream.layout.is_empty() { "an unknown layout" } else { &stream.layout }
            ));
        }
        pan
    } else {
        None
    };
    match &pan {
        Some(pan) => cmd.args(["-af", pan.as_str()]),
        None => cmd.args(["-ac", &channels.to_string()]),
    };
    if !layout.is_empty() {
        cmd.args(["-ch_layout", layout]);
    }
    cmd.args(["-c:a", "pcm_f32le", "-f", "f32le", "-"]);
    cmd
}

pub struct Job {
    pub input: PathBuf,
    pub stream: AudioStream,
    pub mode: StretchMode,
    /// Output fps / input fps, as shown in the toolbar.
    pub factor: f64,
    pub edit: Edit,
    pub output: PathBuf,
    /// Length of the second track before stretching, if known (for the progress bar).
    pub duration: Option<f64>,
    /// The original track's file and stream, for the gaps filled from it (None: there is no original).
    pub original: Option<(PathBuf, AudioStream)>,
    /// How the original's channels are brought to the second track's for those gaps.
    pub fill_downmix: Option<FillDownmix>,
    /// The original's upfront mono mixdown, which the compressor of the original's fills listens to.
    pub original_mix: Option<Arc<dyn SampleSource>>,
    pub settings: Settings,
    /// Frame-based export (see `frame_export`): the second track's frame grid. The settings do not apply then.
    pub frames: Option<crate::frames::FrameGrid>,
    /// Frame-based editing was on (written to the project file).
    pub frame_based: bool,
    /// Frame-based export with the fills copied from the original's frames: the original's frame grid (`original` is
    /// its file and stream). None: the fills are rendered and encoded like everything else.
    pub fill_grid: Option<crate::frames::FrameGrid>,
    /// Copying the fills from the original's frames was switched on (written to the project file).
    pub frame_copy_fills: bool,
}

/// The result of an export.
pub struct Finished {
    /// Length of the written file.
    pub seconds: f64,
    /// What the normalization did (None: it was off).
    pub note: Option<String>,
    /// Samples above full scale in the pass that wrote the file (individual channel samples).
    pub over: u64,
    /// The highest sample magnitude of that pass (linear, after the gain).
    pub out_peak: f32,
    /// Whether the samples above full scale are really clipped in the file (see `ExportFormat::clips`).
    pub clips: bool,
    /// What to do about the samples above full scale (depends on the normalization).
    pub advice: &'static str,
    /// The frame-based export's report (None: an ordinary export).
    pub frame: Option<crate::frame_export::Report>,
}

pub struct Running {
    pub output: PathBuf,
    /// When the export started (for the ETA).
    pub started: std::time::Instant,
    pub progress: Arc<Progress>,
    /// Expected number of output frames (0 if unknown).
    pub estimate: u64,
    pub rx: Receiver<Result<Finished, String>>,
    /// 2 with normalization (measuring, then encoding), else 1.
    pub passes: u32,
    /// The pass that runs now, from 1.
    pass: Arc<AtomicU32>,
    /// When the second pass started.
    pass_started: Arc<Mutex<Option<std::time::Instant>>>,
    /// Frame-based export: the stage it is in (see `crate::frame_export::STAGES`).
    frame_stage: Option<Arc<AtomicU32>>,
}

impl Running {
    /// Cancels the export and waits (at most 5 seconds) until its processes are ended and its temporary files removed:
    /// for quitting the program.
    pub fn stop_and_wait(self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
        let _ = self.rx.recv_timeout(std::time::Duration::from_secs(5));
    }

    /// Fraction of the current pass.
    fn pass_fraction(&self) -> Option<f64> {
        (self.estimate > 0).then(|| (self.progress.frames.load(Ordering::Relaxed) as f64 / self.estimate as f64).min(1.0))
    }

    /// Fraction of the whole export: each pass is its share.
    pub fn fraction(&self) -> Option<f32> {
        if let Some(stage) = &self.frame_stage {
            // Only the encoding stage has a length.
            return (stage.load(Ordering::Relaxed) == crate::frame_export::STAGE_ENCODING).then(|| self.pass_fraction()).flatten().map(|f| f as f32);
        }
        let f = self.pass_fraction()?;
        let done = self.pass.load(Ordering::Relaxed).saturating_sub(1).min(self.passes - 1) as f64;
        Some(((done + f) / self.passes as f64) as f32)
    }

    /// What the progress bar is about.
    pub fn label(&self) -> &'static str {
        if let Some(stage) = &self.frame_stage {
            return tr(crate::frame_export::STAGES[(stage.load(Ordering::Relaxed) as usize).min(crate::frame_export::STAGES.len() - 1)]);
        }
        match (self.passes, self.pass.load(Ordering::Relaxed)) {
            (1, _) => tr("exporting"),
            (_, 1) => tr("Measuring (1/2)"),
            _ => tr("Encoding (2/2)"),
        }
    }

    /// Estimated seconds left. In the measuring pass the encoding is assumed to take as long; in the encoding pass
    /// only its own speed counts.
    pub fn eta(&self) -> Option<f64> {
        if self.frame_stage.as_ref().is_some_and(|stage| stage.load(Ordering::Relaxed) != crate::frame_export::STAGE_ENCODING) {
            return None;
        }
        let f = self.pass_fraction().filter(|f| *f > 0.0)?;
        let pass = self.pass.load(Ordering::Relaxed);
        if self.passes == 1 || pass >= 2 {
            let since = if self.passes == 1 { self.started } else { (*self.pass_started.lock().unwrap())? };
            let e = since.elapsed().as_secs_f64();
            (e >= 2.0).then(|| e * (1.0 - f) / f)
        } else {
            let e = self.started.elapsed().as_secs_f64();
            (e >= 2.0).then(|| e * (2.0 - f) / f)
        }
    }
}

/// Whether both paths are the same file, also through links and other spellings. A path that does not exist is only the
/// same as itself.
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    let full = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return (x.dev(), x.ino()) == (y.dev(), y.ino());
        }
    }
    full(a) == full(b)
}

/// Whether writing the export to `output` and its project file to `list` would write over one of the files in `inputs`,
/// or one over the other.
pub(crate) fn overwrites_input(output: &Path, list: &Path, inputs: &[&Path]) -> bool {
    same_file(output, list) || inputs.iter().any(|i| same_file(output, i) || same_file(list, i))
}

/// A file made by `create_temporary`: removed when dropped, unless it was renamed away.
pub(crate) struct Temporary(pub(crate) PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Temporary {
    /// Renames the finished file to `output`, replacing what is there. If that fails (the target may be open in a
    /// player) the file is whole, so it is kept and the error says where.
    pub(crate) fn rename_over(mut self, output: &Path) -> Result<(), String> {
        if let Err(e) = std::fs::rename(&self.0, output) {
            let kept = std::mem::take(&mut self.0);
            return Err(trf!("The file could not be renamed ({error}). It is kept as {name}", error = e, name = kept.display()));
        }
        // The name is free again: nothing to remove.
        self.0 = PathBuf::new();
        Ok(())
    }
}

/// A new, empty `<name>.hdsync-part` next to the output (numbered when that is there): only a file made here is written
/// and removed.
pub(crate) fn create_temporary(output: &Path) -> std::io::Result<Temporary> {
    let name = output.file_name().map(std::ffi::OsStr::to_owned).unwrap_or_default();
    let mut number = 0;
    loop {
        let mut name = name.clone();
        if number > 0 {
            name.push(format!(".{number}"));
        }
        name.push(".hdsync-part");
        let path = output.with_file_name(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(Temporary(path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && number < 1000 => number += 1,
            Err(e) => return Err(e),
        }
    }
}

/// The project file that goes next to the export: `<second track name>.<PROJECT_EXT>`.
pub fn project_path(output: &Path, second: &Path) -> PathBuf {
    crate::project::project_path_for(second, output.parent().unwrap_or(Path::new("")))
}

/// What the project file stores besides the job: the frame rate settings and the position line.
pub struct ListMeta {
    pub fps_in: String,
    pub fps_out: String,
    pub pos: f64,
    /// The external video of the preview.
    pub video: Option<PathBuf>,
}

/// Text of the project file (see `docs/project_file.md`).
pub fn project_text(job: &Job, meta: &ListMeta) -> String {
    crate::project::write(&crate::project::Project {
        original: job.original.as_ref().map(|(p, st)| (p.clone(), st.audio_index)),
        original_downmix: job.original.as_ref().and_then(|_| job.fill_downmix),
        second: (job.input.clone(), job.stream.audio_index),
        video: job.original.as_ref().and(meta.video.clone()),
        stretch_mode: job.mode,
        fps_in: meta.fps_in.clone(),
        fps_out: meta.fps_out.clone(),
        pos: meta.pos,
        frame_based: job.frame_based,
        frame_copy_fills: job.frame_copy_fills,
        edit: job.edit.clone(),
    })
}

fn stderr_reader(stderr: Option<ChildStderr>) -> Option<JoinHandle<String>> {
    stderr.map(|mut e| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = e.read_to_string(&mut text);
            text
        })
    })
}

/// A child process with its stderr collected on a thread.
pub(crate) struct Proc {
    name: &'static str,
    pub(crate) child: Child,
    stderr: Option<JoinHandle<String>>,
}

impl Proc {
    pub(crate) fn new(name: &'static str, mut child: Child) -> Self {
        let stderr = stderr_reader(child.stderr.take());
        Self { name, child, stderr }
    }

    pub(crate) fn finish(self) -> Result<(), String> {
        self.finish_text().map(|_| ())
    }

    /// Waits and returns what it printed on stderr; an error carries the last line ffmpeg or sox printed.
    pub(crate) fn finish_text(mut self) -> Result<String, String> {
        let status = self.child.wait().map_err(|e| format!("{}: {e}", self.name))?;
        let text = self.stderr.take().and_then(|h| h.join().ok()).unwrap_or_default();
        if status.success() {
            Ok(text)
        } else {
            let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(tr("failed")).trim().to_owned();
            Err(format!("{}: {last}", self.name))
        }
    }

    pub(crate) fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A child's stdout that can be held by two owners (see `run`).
struct SharedPipe(Arc<Mutex<std::process::ChildStdout>>);

impl Read for SharedPipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().read(buf)
    }
}

/// Keeps Ctrl+C in the terminal from ending an export's child while the window asks what to do: unix sends it to
/// the whole process group, so the child gets one of its own.
pub(crate) fn own_group(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    cmd
}

pub(crate) fn spawn(name: &'static str, cmd: &mut std::process::Command) -> Result<Proc, String> {
    own_group(cmd).spawn().map(|c| Proc::new(name, c)).map_err(|e| trf!("cannot run {name}: {error}", name, error = e))
}

/// The sox effects (name and arguments) that stretch and pitch the second track: Resample `speed <factor>`, Time-stretch
/// `tempo <factor>`, then `pitch <cents>` in Resample and Untouched mode when the pitch is not 0. Empty when sox is not needed.
pub(crate) fn sox_effects(mode: StretchMode, factor: f64, cents: f64) -> Vec<String> {
    let mut args = Vec::new();
    match mode {
        StretchMode::Resample => args.extend(["speed".to_owned(), format!("{factor:.15}")]),
        StretchMode::TimeStretch => args.extend(["tempo".to_owned(), format!("{factor:.15}")]),
        StretchMode::Untouched => {}
    }
    let cents = crate::pitch::applied_cents(mode, cents);
    if cents != 0.0 {
        args.extend(["pitch".to_owned(), format!("{cents:.4}")]);
    }
    args
}

/// The length of the output in frames, for the progress: the output ends where the last segment ends, at the
/// tail or the end of the track (`source_len`, seconds of the stretched second track), at the segment's offset.
fn expected_frames(edit: &Edit, source_len: f64, rate: u32) -> u64 {
    let end = edit.tail.map_or(source_len, |t| t.min(source_len));
    (end * rate as f64 - (edit.offsets.last().copied().unwrap_or(0.0) * rate as f64).round()).max(0.0) as u64
}

/// Starts the export on a thread. The result is the length of the written file in seconds.
pub fn start(tools: &Tools, job: Job, ctx: eframe::egui::Context) -> Result<Running, String> {
    let rate = job.stream.sample_rate;
    let channels = job.stream.channels as usize;
    if channels == 0 || rate == 0 {
        return Err(tr("the second track's channel count or sample rate is unknown").into());
    }
    if let Some(grid) = job.frames {
        return start_frames(tools, job, grid, ctx);
    }
    if let Some(why) = job.settings.format.unavailable(channels, &job.stream.layout, rate) {
        return Err(trf!("cannot export as {format}: {reason}", format = job.settings.format.label(), reason = why));
    }
    let stretch = sox_effects(job.mode, job.factor, job.edit.pitch_cents);
    let sox = match (stretch.is_empty(), &tools.sox) {
        (false, None) => return Err(tr("sox was not found: download it with Tools setup, or put it next to hdsync or add it to PATH").into()),
        (_, sox) => sox.clone(),
    };
    if job.mode != StretchMode::Untouched && !(job.factor.is_finite() && job.factor > 0.0) {
        return Err(tr("the frame rates are not valid").into());
    }
    // The pitch keeps the length: only the stretch changes it.
    let speed = if job.mode != StretchMode::Untouched { job.factor } else { 1.0 };
    let estimate = job
        .duration
        .map(|d| expected_frames(&job.edit, d / speed, rate))
        .unwrap_or(0);
    let progress = Arc::new(Progress::default());
    let (tx, rx) = crossbeam_channel::bounded(1);
    let tools = tools.clone();
    let output = job.output.clone();
    let prog = progress.clone();
    let passes = if job.settings.two_passes() { 2 } else { 1 };
    let pass = Arc::new(AtomicU32::new(1));
    let pass_started = Arc::new(Mutex::new(None));
    let state = (pass.clone(), pass_started.clone());
    std::thread::spawn(move || {
        let result = run(&tools, sox.as_deref(), &stretch, &job, channels, &prog, &state);
        let clips = job.settings.clips();
        let advice = match job.settings.normalize {
            Normalize::Off => tr("lower the original's gain or use Peak/LUFS normalization"),
            Normalize::Peak => tr("lower the peak target"),
            Normalize::Lufs => tr("lower the true-peak ceiling"),
        };
        let _ = tx.send(result.map(|(frames, note, over, out_peak)| Finished {
            seconds: frames as f64 / rate as f64,
            note,
            over,
            out_peak,
            clips,
            advice,
            frame: None,
        }));
        ctx.request_repaint();
    });
    Ok(Running { output, started: std::time::Instant::now(), progress, estimate, rx, passes, pass, pass_started, frame_stage: None })
}

/// The frame-based export (see `frame_export`) on a thread.
fn start_frames(tools: &Tools, job: Job, grid: crate::frames::FrameGrid, ctx: eframe::egui::Context) -> Result<Running, String> {
    let rate = job.stream.sample_rate;
    let estimate = job.duration.map(|d| expected_frames(&job.edit, d, rate)).unwrap_or(0);
    let progress = Arc::new(Progress::default());
    let (tx, rx) = crossbeam_channel::bounded(1);
    let tools = tools.clone();
    let output = job.output.clone();
    let prog = progress.clone();
    let stage = Arc::new(AtomicU32::new(0));
    let thread_stage = stage.clone();
    std::thread::spawn(move || {
        let result = crate::frame_export::run(&tools, &job, &grid, &prog, &thread_stage);
        let _ = tx.send(result.map(|report| Finished {
            seconds: report.seconds,
            note: None,
            over: 0,
            out_peak: 0.0,
            clips: false,
            advice: "",
            frame: Some(report),
        }));
        ctx.request_repaint();
    });
    Ok(Running { output, started: std::time::Instant::now(), progress, estimate, rx, passes: 1, pass: Arc::new(AtomicU32::new(1)), pass_started: Arc::new(Mutex::new(None)), frame_stage: Some(stage) })
}

/// What the pass writes its f32 samples to.
enum Sink {
    /// An ffmpeg that encodes or measures.
    Process(&'static str, std::process::Command),
    /// Nowhere (only the peak is tracked).
    Discard,
}

struct PassResult {
    frames: u64,
    /// The highest sample magnitude of the cut audio (before any gain).
    peak: f32,
    /// Samples above full scale after the gain, and the highest magnitude after the gain.
    over: u64,
    out_peak: f32,
    /// What the ffmpeg of the sink printed.
    stderr: String,
}

/// The two passes (or one): returns the number of frames written and the note of the normalization.
fn run(
    tools: &Tools,
    sox: Option<&Path>,
    stretch: &[String],
    job: &Job,
    channels: usize,
    progress: &Progress,
    state: &(Arc<AtomicU32>, Arc<Mutex<Option<std::time::Instant>>>),
) -> Result<(u64, Option<String>, u64, f32), String> {
    let rate = job.stream.sample_rate;
    let s = &job.settings;
    let layout = job.stream.layout.as_str();
    let (mut gain, mut note) = (1.0f32, None);
    if s.two_passes() {
        // Only the sample peak needs no ffmpeg: the pass counts it itself.
        let sink = if s.normalize == Normalize::Peak {
            Sink::Discard
        } else {
            let mut cmd = ffmpeg::command(&tools.ffmpeg);
            cmd.args(measure_args(channels, layout, rate));
            Sink::Process(tr("ffmpeg (measuring)"), cmd)
        };
        let r = run_pass(tools, sox, stretch, job, channels, progress, sink, 1.0)?;
        let mut m = if s.normalize == Normalize::Peak {
            Measurement { integrated: f64::NEG_INFINITY, sample_peak: to_db(r.peak as f64), true_peak: f64::NEG_INFINITY }
        } else {
            parse_ebur128(&r.stderr).ok_or(tr("ffmpeg (measuring): no loudness summary"))?
        };
        // ebur128 prints one decimal, the pass knows the sample peak exactly.
        m.sample_peak = to_db(r.peak as f64);
        let plan = plan_gain(s, &m);
        crate::console::log(format!("export normalization: {m:?}, {}", plan.note));
        gain = 10f64.powf(plan.gain_db / 20.0) as f32;
        note = Some(plan.note);
        if progress.cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        progress.frames.store(0, Ordering::Relaxed);
        *state.1.lock().unwrap() = Some(std::time::Instant::now());
        state.0.store(2, Ordering::Relaxed);
    }
    // The encoder writes to a temporary file, so an existing output stays as it is until the new one is complete (the
    // format is given with `-f`: the temporary name has no useful extension).
    let temporary = create_temporary(&job.output).map_err(|e| trf!("cannot write {path}: {error}", path = job.output.display(), error = e))?;
    let mut cmd = ffmpeg::command(&tools.ffmpeg);
    cmd.args(encoder_args(s, channels, layout, rate)).arg(&temporary.0);
    let r = run_pass(tools, sox, stretch, job, channels, progress, Sink::Process(tr("ffmpeg (encoding)"), cmd), gain)?;
    // The last chance to leave what is at the target as it was.
    if progress.cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    temporary.rename_over(&job.output)?;
    Ok((r.frames, note, r.over, r.out_peak))
}

/// One run of the pipeline (decode, stretch, cut) into `sink`, with `gain` applied to the samples.
fn run_pass(
    tools: &Tools,
    sox: Option<&Path>,
    stretch: &[String],
    job: &Job,
    channels: usize,
    progress: &Progress,
    sink: Sink,
    gain: f32,
) -> Result<PassResult, String> {
    // The encoder (or the measuring ffmpeg), or nothing.
    let mut encoder: Option<Proc> = None;
    let mut enc_in: Box<dyn Write> = Box::new(std::io::sink());
    if let Sink::Process(name, mut cmd) = sink {
        cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut p = spawn(name, &mut cmd)?;
        enc_in = Box::new(p.child.stdin.take().unwrap());
        encoder = Some(p);
    }
    let mut tap = Tap { inner: enc_in, gain, peak: 0.0, over: 0, out_peak: 0.0, buf: Vec::new() };
    let result = pipeline(tools, sox, stretch, job, channels, progress, &mut tap);
    let (peak, over, out_peak) = (tap.peak, tap.over, tap.out_peak);
    drop(tap);
    match result {
        Ok((frames, decoder_error)) => {
            let mut first_err = decoder_error;
            let mut stderr = String::new();
            if let Some(p) = encoder {
                match p.finish_text() {
                    Ok(text) => stderr = text,
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
            }
            match first_err {
                Some(e) => Err(e),
                None => Ok(PassResult { frames, peak, over, out_peak, stderr }),
            }
        }
        Err(PipeError::Failed(e)) => {
            encoder.into_iter().for_each(Proc::kill);
            Err(e)
        }
        Err(PipeError::Cancelled) => {
            encoder.into_iter().for_each(Proc::kill);
            Err("cancelled".into())
        }
        // A broken pipe usually means the encoder failed: report its message.
        Err(PipeError::Render(e)) => match encoder.map(Proc::finish) {
            Some(Err(enc_err)) => Err(enc_err),
            _ => Err(trf!("export: {error}", error = e)),
        },
    }
}

/// Why `pipeline` stopped.
pub(crate) enum PipeError {
    /// The export was cancelled.
    Cancelled,
    /// A process failed or could not be started (the message says which).
    Failed(String),
    /// Writing the output failed (a broken pipe: the consumer may have a message of its own).
    Render(std::io::Error),
}

/// The decoding half of a pass: the second track is decoded (and stretched by sox), cut with `job.edit`, filled from
/// the original and written as interleaved f32 to `out`. Returns the number of frames written and the first error a
/// decoder reported when it ended (the output is complete then, but should not be trusted).
pub(crate) fn pipeline<W: Write>(
    tools: &Tools,
    sox: Option<&Path>,
    stretch: &[String],
    job: &Job,
    channels: usize,
    progress: &Progress,
    out: &mut W,
) -> Result<(u64, Option<String>), PipeError> {
    let rate = job.stream.sample_rate;
    // Decoder: the chosen stream at full rate, all channels, no dynamic range compression.
    let mut dec = ffmpeg::command(&tools.ffmpeg);
    dec.args(["-nostdin", "-hide_banner", "-v", "error", "-drc_scale", "0"]);
    dec.arg("-i").arg(&job.input);
    dec.args(["-map", &format!("0:a:{}", job.stream.audio_index), "-vn", "-sn", "-dn"]);
    if !stretch.is_empty() {
        dec.args(["-f", "sox", "-"]);
    } else {
        dec.args(["-c:a", "pcm_f32le", "-f", "f32le", "-"]);
    }
    dec.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut procs: Vec<Proc> = Vec::new();
    let mut decoder = spawn(tr("ffmpeg (decoding)"), &mut dec).map_err(PipeError::Failed)?;
    let dec_out = decoder.child.stdout.take().unwrap();
    procs.push(decoder);

    // sox: the same as `sox -p ... speed|tempo factor` (and `pitch cents`), but writing 32-bit float.
    let source: Box<dyn Read + Send> = match (stretch.is_empty(), sox) {
        (false, Some(sox)) => {
            let mut cmd = ffmpeg::command(sox);
            cmd.args(["-V1", "-t", "sox", "-"])
                .args(["-t", "raw", "-e", "floating-point", "-b", "32", "-L", "-r", &rate.to_string(), "-c", &channels.to_string(), "-"])
                .args(stretch)
                .stdin(Stdio::from(dec_out))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut p = match spawn("sox", &mut cmd) {
                Ok(p) => p,
                Err(e) => {
                    procs.into_iter().for_each(Proc::kill);
                    return Err(PipeError::Failed(e));
                }
            };
            let out = p.child.stdout.take().unwrap();
            procs.push(p);
            Box::new(out)
        }
        _ => Box::new(dec_out),
    };

    // The original track at the export's rate and channels, for the gaps filled from it.
    let mut orig_proc: Option<Proc> = None;
    let mut original: Option<Box<dyn Read + Send>> = None;
    let mut orig_keep = None;
    if let (Some((path, stream)), true) = (&job.original, job.edit.joins().iter().any(|j| j.fill_range().is_some())) {
        let mut cmd = original_decode_command(tools, path, stream, channels, &job.stream.layout, job.fill_downmix.unwrap_or(FillDownmix::Ffmpeg), Some(rate));
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        match spawn(tr("ffmpeg (decoding the original)"), &mut cmd) {
            Ok(mut p) => {
                // One handle goes to the cutter, one stays here so the pipe stays open until the end.
                let out = Arc::new(Mutex::new(p.child.stdout.take().unwrap()));
                original = Some(Box::new(SharedPipe(out.clone())));
                orig_keep = Some(out);
                orig_proc = Some(p);
            }
            Err(e) => {
                procs.into_iter().for_each(Proc::kill);
                return Err(PipeError::Failed(e));
            }
        }
    }

    // The gain of the original's fills: the compressor runs over the original's mixdown from its start.
    let mut curve = match (&job.original_mix, &original) {
        (Some(mix), Some(_)) => Some(crate::drc::GainCurve::new(mix.clone(), &job.edit.original_fx, 0)),
        _ => None,
    };
    let result = cut::render(&job.edit, rate, channels, source, original, curve.as_mut(), out, progress);
    match result {
        Ok(frames) => {
            // The original is not read to its end: a decoder that already failed on its own is an error
            // (its pipe is still open here, so it cannot have failed on that), else stop it.
            if let Some(mut p) = orig_proc.take() {
                let mut failed = false;
                for _ in 0..30 {
                    match p.child.try_wait() {
                        Ok(Some(status)) => {
                            failed = !status.success();
                            break;
                        }
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(_) => break,
                    }
                }
                if failed {
                    procs.into_iter().for_each(Proc::kill);
                    return Err(PipeError::Failed(p.finish().err().unwrap_or_else(|| tr("failed").into())));
                }
                p.kill();
            }
            drop(orig_keep);
            // The decoders are done once their output has been read to the end.
            let mut first_err = None;
            for p in procs {
                if let Err(e) = p.finish() {
                    first_err.get_or_insert(e);
                }
            }
            Ok((frames, first_err))
        }
        Err(e) => {
            procs.into_iter().for_each(Proc::kill);
            drop(orig_keep);
            if let Some(p) = orig_proc.take() {
                p.kill();
            }
            if progress.cancel.load(Ordering::Relaxed) {
                return Err(PipeError::Cancelled);
            }
            Err(PipeError::Render(e))
        }
    }
}

/// The channels (in ffmpeg's names) of the layouts `dolby_pan` knows.
fn layout_channels(layout: &str) -> Option<&'static [&'static str]> {
    Some(match layout {
        "mono" => &["FC"],
        "stereo" => &["FL", "FR"],
        "5.1" => &["FL", "FR", "FC", "LFE", "BL", "BR"],
        "5.1(side)" => &["FL", "FR", "FC", "LFE", "SL", "SR"],
        "7.1" => &["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR"],
        _ => return None,
    })
}

/// An ffmpeg `pan` filter that brings audio of channel layout `from` to `to_channels` channels with the Dolby
/// coefficients (not normalized, unlike ffmpeg's `-ac`), or None for a layout or combination it does not know.
/// Down to stereo (Lo/Ro): L = FL + 0.7071 FC + 0.7071 surround left (side and back), R likewise, LFE dropped.
/// 7.1 to 5.1: the side and back surrounds are summed at 0.7071. Mono: 0.5 L + 0.5 R of the stereo mix.
/// Stereo up to 5.1 or 7.1: FL and FR stay, the others are silent.
pub fn dolby_pan(from: &str, to_channels: usize) -> Option<String> {
    const K: f64 = 0.7071;
    let src = layout_channels(from)?;
    // Output layout and, per output channel, the input channels with their gains.
    let (layout, outs): (&str, Vec<(&str, Vec<(&str, f64)>)>) = match (src.len(), to_channels) {
        (n, 1 | 2) if n > 2 || (n == 2 && to_channels == 1) => {
            let side = |names: [&'static str; 2], front: &'static str| {
                let mut v = vec![(front, 1.0)];
                if src.contains(&"FC") {
                    v.push(("FC", K));
                }
                v.extend(names.into_iter().filter(|c| src.contains(c)).map(|c| (c, K)));
                v
            };
            let (l, r) = if n == 2 {
                (vec![("FL", 1.0)], vec![("FR", 1.0)])
            } else {
                (side(["SL", "BL"], "FL"), side(["SR", "BR"], "FR"))
            };
            if to_channels == 2 {
                ("stereo", vec![("FL", l), ("FR", r)])
            } else {
                let mono = l.into_iter().chain(r).map(|(c, g)| (c, g * 0.5)).collect();
                ("mono", vec![("FC", mono)])
            }
        }
        (2, 6) => ("5.1(side)", vec![("FL", vec![("FL", 1.0)]), ("FR", vec![("FR", 1.0)])]),
        (2, 8) => ("7.1", vec![("FL", vec![("FL", 1.0)]), ("FR", vec![("FR", 1.0)])]),
        (8, 6) => (
            "5.1(side)",
            vec![
                ("FL", vec![("FL", 1.0)]),
                ("FR", vec![("FR", 1.0)]),
                ("FC", vec![("FC", 1.0)]),
                ("LFE", vec![("LFE", 1.0)]),
                ("SL", vec![("SL", K), ("BL", K)]),
                ("SR", vec![("SR", K), ("BR", K)]),
            ],
        ),
        _ => return None,
    };
    let gain = |g: f64| {
        let t = format!("{g:.5}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    let mut text = format!("pan={layout}");
    for (out, terms) in outs {
        // Same channel twice (mono from stereo and centre): add the gains up.
        let mut sum: Vec<(&str, f64)> = Vec::new();
        for (c, g) in terms {
            match sum.iter_mut().find(|(n, _)| *n == c) {
                Some(e) => e.1 += g,
                None => sum.push((c, g)),
            }
        }
        let expr: Vec<String> = sum.iter().map(|(c, g)| if *g == 1.0 { (*c).to_owned() } else { format!("{}*{c}", gain(*g)) }).collect();
        text += &format!("|{out}={}", expr.join("+"));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::{GapFill, GapMode};
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    #[test]
    fn an_export_child_has_a_process_group_of_its_own() {
        let mut p = spawn("sleep", std::process::Command::new("sleep").arg("10")).unwrap();
        // SAFETY: getpgid only reads; 0 is this process.
        let (ours, theirs) = unsafe { (libc::getpgid(0), libc::getpgid(p.child.id() as libc::pid_t)) };
        let _ = p.child.kill();
        let _ = p.child.wait();
        assert_eq!(theirs, p.child.id() as libc::pid_t);
        assert_ne!(theirs, ours);
    }

    /// A 10 s 5.1 test signal made with ffmpeg, or None when ffmpeg is missing.
    fn make_input(dir: &Path) -> Option<(Tools, PathBuf, AudioStream)> {
        let tools = ffmpeg::locate(crate::config::ToolsMode::Auto, "", "")?;
        let input = dir.join("in.flac");
        let ok = ffmpeg::command(&tools.ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=10"])
            .args(["-af", "pan=5.1(side)|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0", "-c:a", "flac"])
            .arg(&input)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "cannot make the test input");
        let stream = ffmpeg::probe(&tools, &input).unwrap().remove(0);
        Some((tools, input, stream))
    }

    #[test]
    fn sox_effects_per_mode_and_pitch() {
        let f = 25.0 / 24.0;
        let factor = format!("{f:.15}");
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Without pitch: exactly the effects of before.
        assert_eq!(sox_effects(StretchMode::Resample, f, 0.0), v(&["speed", &factor]));
        assert_eq!(sox_effects(StretchMode::TimeStretch, f, 0.0), v(&["tempo", &factor]));
        assert!(sox_effects(StretchMode::Untouched, f, 0.0).is_empty());
        // With pitch.
        assert_eq!(sox_effects(StretchMode::Resample, f, -71.6667), v(&["speed", &factor, "pitch", "-71.6667"]));
        assert_eq!(sox_effects(StretchMode::Untouched, f, 38.0), v(&["pitch", "38.0000"]));
        // Time-stretch keeps the pitch: the setting is not applied.
        assert_eq!(sox_effects(StretchMode::TimeStretch, f, 38.0), v(&["tempo", &factor]));
    }

    fn export(tools: &Tools, job: Job) -> f64 {
        let output = job.output.clone();
        let running = start(tools, job, eframe::egui::Context::default()).unwrap();
        let t = Instant::now();
        let seconds = loop {
            if let Ok(r) = running.rx.try_recv() {
                break r.unwrap().seconds;
            }
            assert!(t.elapsed() < Duration::from_secs(120), "export timeout");
            std::thread::sleep(Duration::from_millis(20));
        };
        let out = ffmpeg::probe(tools, &output).unwrap().remove(0);
        assert_eq!(out.codec, "pcm_s24le");
        assert_eq!(out.channels, 6);
        assert_eq!(out.sample_rate, 48000);
        seconds
    }

    #[test]
    fn untouched_export_is_sample_exact() {
        let dir = std::env::temp_dir().join(format!("hdsync-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let Some((tools, input, stream)) = make_input(&dir) else {
            println!("skipped: ffmpeg not found");
            return;
        };
        let edit = Edit { cuts: vec![4.0], resume: vec![4.0], head: None, tail: None, offsets: vec![-0.1, 0.25], gaps: vec![GapFill::default()], original_fx: Default::default(), pitch_cents: 0.0 };
        let job = Job { input: input.clone(), stream: stream.clone(), mode: StretchMode::Untouched, factor: 1.0, edit, output: dir.join("untouched.wav"), duration: Some(10.0), original: None, fill_downmix: None, original_mix: None, settings: Settings::default(), frames: None, frame_based: false, fill_grid: None, frame_copy_fills: false };
        let seconds = export(&tools, job);
        assert_eq!((seconds * 48000.0).round() as i64, 480_000 - 12_000);

        if tools.sox.is_some() {
            let factor = (24000.0 / 1001.0) / 25.0;
            let edit = Edit { cuts: vec![5.0], resume: vec![5.0], head: None, tail: None, offsets: vec![0.5, 0.2], gaps: vec![GapFill::default()], original_fx: Default::default(), pitch_cents: 0.0 };
            let job = Job { input, stream, mode: StretchMode::Resample, factor, edit, output: dir.join("resample.wav"), duration: Some(10.0), original: None, fill_downmix: None, original_mix: None, settings: Settings::default(), frames: None, frame_based: false, fill_grid: None, frame_copy_fills: false };
            let seconds = export(&tools, job);
            assert!((seconds - (10.0 / factor - 0.2)).abs() < 0.002, "{seconds}");
        } else {
            println!("sox not found: stretching not tested");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    const SUMMARY_51: &str = "[Parsed_ebur128_0 @ 0x74e700002280] Summary:

  Integrated loudness:
    I:         -19.2 LUFS
    Threshold: -29.2 LUFS

  Loudness range:
    LRA:         0.0 LU
    Threshold: -39.2 LUFS
    LRA low:   -19.2 LUFS
    LRA high:  -19.2 LUFS

  Sample peak:
    Peak:      -18.1 dBFS

  True peak:
    Peak:      -17.9 dBFS
[out#0/null @ 0x5e683a5144c0] video:0KiB audio:2812KiB subtitle:0KiB other streams:0KiB global headers:0KiB muxing overhead: unknown
size=N/A time=00:00:05.00 bitrate=N/A speed=74.4x elapsed=0:00:00.06    
";

    const SUMMARY_SILENT: &str = "Output #0, null, to 'pipe:':
[Parsed_ebur128_0 @ 0x7a1840002280] Summary:

  Integrated loudness:
    I:         -70.0 LUFS
    Threshold:   0.0 LUFS

  Loudness range:
    LRA:         0.0 LU
    Threshold:   0.0 LUFS
    LRA low:     0.0 LUFS
    LRA high:    0.0 LUFS

  Sample peak:
    Peak:       -inf dBFS

  True peak:
    Peak:       -inf dBFS
[out#0/null @ 0x588ecd09b4c0] video:0KiB audio:938KiB
";

    #[test]
    fn ebur128_summary_is_parsed() {
        let m = parse_ebur128(SUMMARY_51).unwrap();
        assert_eq!(m, Measurement { integrated: -19.2, sample_peak: -18.1, true_peak: -17.9 });
        let m = parse_ebur128(SUMMARY_SILENT).unwrap();
        assert_eq!((m.integrated, m.sample_peak, m.true_peak), (-70.0, f64::NEG_INFINITY, f64::NEG_INFINITY));
        assert_eq!(parse_ebur128("Error opening input"), None);
        assert_eq!(parse_ebur128("Summary:\n\n  Integrated loudness:\n    I:         -19.2 LUFS\n"), None);
    }

    #[test]
    fn gain_plans() {
        let m = parse_ebur128(SUMMARY_51).unwrap();
        let base = Settings::default();
        let peak = Settings { normalize: Normalize::Peak, peak_db: -1.0, ..base.clone() };
        assert!((plan_gain(&peak, &m).gain_db - 17.1).abs() < 1e-9);
        // -23 LUFS needs -3.8 dB, which is fine under a -1 dBTP ceiling.
        let lufs = Settings { normalize: Normalize::Lufs, lufs: -23.0, tp_ceiling: -1.0, ..base.clone() };
        let p = plan_gain(&lufs, &m);
        assert!((p.gain_db + 3.8).abs() < 1e-9 && p.note.contains("-23.0 LUFS"), "{p:?}");
        // -5 LUFS needs +14.2 dB, but a -10 dBTP ceiling allows only +7.9 dB.
        let loud = Settings { lufs: -5.0, tp_ceiling: -10.0, ..lufs.clone() };
        let p = plan_gain(&loud, &m);
        assert!((p.gain_db - 7.9).abs() < 1e-9, "{p:?}");
        assert_eq!(p.note, "-11.3 LUFS, held back by the -10 dBTP ceiling (+7.9 dB)");
        let silent = parse_ebur128(SUMMARY_SILENT).unwrap();
        assert_eq!(plan_gain(&lufs, &silent).gain_db, 0.0);
        assert_eq!(plan_gain(&Settings { normalize: Normalize::Peak, ..base }, &silent).gain_db, 0.0);
    }

    /// ebur128 of a file, like the measuring pass.
    fn measure_file(tools: &Tools, file: &Path) -> Measurement {
        let out = ffmpeg::command(&tools.ffmpeg)
            .args(["-hide_banner", "-nostats", "-v", "info", "-i"])
            .arg(file)
            .args(["-af", "ebur128=peak=true+sample:framelog=quiet", "-f", "null", "-"])
            .output()
            .unwrap();
        parse_ebur128(&String::from_utf8_lossy(&out.stderr)).unwrap()
    }

    #[test]
    fn normalized_export_reaches_the_target() {
        let dir = std::env::temp_dir().join(format!("hdsync-export-norm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let Some((tools, input, stream)) = make_input(&dir) else {
            println!("skipped: ffmpeg not found");
            return;
        };
        let job = |name: &str, settings: Settings| Job {
            input: input.clone(),
            stream: stream.clone(),
            mode: StretchMode::Untouched,
            factor: 1.0,
            edit: Edit { cuts: vec![], resume: vec![], head: None, tail: None, offsets: vec![0.0], gaps: vec![], original_fx: Default::default(), pitch_cents: 0.0 },
            output: dir.join(name),
            duration: Some(10.0),
            original: None,
            fill_downmix: None,
            original_mix: None,
            settings,
            frames: None,
            frame_based: false,
            fill_grid: None,
            frame_copy_fills: false,
        };
        let lufs = Settings { normalize: Normalize::Lufs, lufs: -30.0, tp_ceiling: 0.0, ..Settings::default() };
        export(&tools, job("lufs.wav", lufs));
        let m = measure_file(&tools, &dir.join("lufs.wav"));
        assert!((m.integrated + 30.0).abs() < 0.2, "{m:?}");
        // Sample peak (no ffmpeg in the measuring pass).
        let peak = Settings { normalize: Normalize::Peak, peak_db: -12.0, ..Settings::default() };
        export(&tools, job("peak.wav", peak));
        let m = measure_file(&tools, &dir.join("peak.wav"));
        assert!((m.sample_peak + 12.0).abs() < 0.2, "{m:?}");
        // A ceiling that holds the loudness back.
        let held = Settings { normalize: Normalize::Lufs, lufs: -5.0, tp_ceiling: -10.0, ..Settings::default() };
        export(&tools, job("held.wav", held));
        let m = measure_file(&tools, &dir.join("held.wav"));
        assert!((m.true_peak + 10.0).abs() < 0.2 && m.integrated < -5.5, "{m:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tap_counts_samples_over_full_scale() {
        let mut out = Vec::new();
        let mut tap = Tap { inner: &mut out, gain: 2.0, peak: 0.0, over: 0, out_peak: 0.0, buf: Vec::new() };
        // After the gain: 1.0 (not over), 1.2, -1.5, 0.4, 3.0.
        let bytes: Vec<u8> = [0.5f32, 0.6, -0.75, 0.2, 1.5].iter().flat_map(|v| v.to_le_bytes()).collect();
        tap.write_all(&bytes).unwrap();
        assert_eq!((tap.over, tap.out_peak, tap.peak), (3, 3.0, 1.5));
    }

    #[test]
    fn tap_applies_gain_and_tracks_the_peak() {
        let mut out = Vec::new();
        let mut tap = Tap { inner: &mut out, gain: 0.5, peak: 0.0, over: 0, out_peak: 0.0, buf: Vec::new() };
        let bytes: Vec<u8> = [0.5f32, -1.0, 0.25].iter().flat_map(|v| v.to_le_bytes()).collect();
        tap.write_all(&bytes).unwrap();
        assert_eq!(tap.peak, 1.0);
        assert_eq!((tap.over, tap.out_peak), (0, 0.5));
        let got: Vec<f32> = out.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        assert_eq!(got, vec![0.25, -0.5, 0.125]);
    }

    fn args(format: ExportFormat, channels: usize, layout: &str, rate: u32, edit: impl Fn(&mut Settings)) -> String {
        let mut s = Settings { format, ..Settings::default() };
        edit(&mut s);
        encoder_args(&s, channels, layout, rate).join(" ")
    }

    #[test]
    fn encoder_arguments_per_format() {
        use ExportFormat::*;
        let head = "-hide_banner -v error -y -f f32le -ar 48000 -ac 6 -ch_layout 5.1 -i -";
        assert_eq!(args(Wav, 6, "5.1", 48000, |_| {}), format!("{head} -c:a pcm_s24le -rf64 auto -f wav"));
        assert_eq!(args(Wav, 6, "5.1", 48000, |s| s.wav_bits = 32), format!("{head} -c:a pcm_f32le -rf64 auto -f wav"));
        assert_eq!(
            args(Wav, 6, "5.1", 48000, |s| s.wav_bits = 16),
            format!("{head} -af aresample=dither_method=triangular -c:a pcm_s16le -rf64 auto -f wav")
        );
        assert_eq!(args(Flac, 6, "5.1", 48000, |_| {}), format!("{head} -c:a flac -sample_fmt s32 -compression_level 5 -f flac"));
        assert_eq!(
            args(Flac, 6, "5.1", 48000, |s| {
                s.flac_bits = 16;
                s.flac_level = 12;
            }),
            format!("{head} -af aresample=dither_method=triangular -c:a flac -sample_fmt s16 -compression_level 12 -f flac")
        );
        assert_eq!(args(Ac3, 6, "5.1", 48000, |_| {}), format!("{head} -c:a ac3 -b:a 640k -dialnorm -31 -f ac3"));
        assert_eq!(args(Eac3, 6, "5.1", 48000, |s| s.dialnorm = -27), format!("{head} -c:a eac3 -b:a 1024k -dialnorm -27 -f eac3"));
        assert_eq!(args(Aac, 6, "5.1", 48000, |_| {}), format!("{head} -c:a aac -b:a 640k -f ipod"));
        assert_eq!(args(Opus, 6, "5.1", 48000, |_| {}), format!("{head} -c:a libopus -b:a 448k -f opus"));
        // Resampling: AC-3 at 96 kHz, Opus at 44.1 kHz; a stereo track without a known layout.
        assert_eq!(
            args(Ac3, 2, "", 96000, |s| s.ac3_bitrate = 384),
            "-hide_banner -v error -y -f f32le -ar 96000 -ac 2 -i - -ar 48000 -c:a ac3 -b:a 384k -dialnorm -31 -f ac3"
        );
        assert_eq!(
            args(Opus, 2, "stereo", 44100, |_| {}),
            "-hide_banner -v error -y -f f32le -ar 44100 -ac 2 -ch_layout stereo -i - -ar 48000 -c:a libopus -b:a 192k -f opus"
        );
        // A bitrate that is not valid for the format moves to the nearest valid one.
        assert!(args(Ac3, 2, "stereo", 48000, |s| s.ac3_bitrate = 450).contains("-b:a 448k"));
        assert_eq!(
            measure_args(6, "5.1", 48000).join(" "),
            "-hide_banner -nostats -v info -f f32le -ar 48000 -ac 6 -ch_layout 5.1 -i - -af ebur128=peak=true+sample:framelog=quiet -f null -"
        );
    }

    #[test]
    fn formats_are_disabled_when_the_track_cannot_use_them() {
        use ExportFormat::*;
        assert!(Ac3.unavailable(8, "7.1", 48000).is_some());
        assert!(Eac3.unavailable(7, "6.1", 48000).is_some());
        assert!(Ac3.unavailable(6, "5.1(side)", 96000).is_none());
        assert!(Ac3.unavailable(3, "2.1", 48000).is_none());
        assert!(Ac3.unavailable(6, "hexagonal", 48000).is_some());
        assert!(Opus.unavailable(9, "", 48000).is_some() && Flac.unavailable(9, "", 48000).is_some());
        assert!(Wav.unavailable(32, "", 48000).is_none());
        assert_eq!((Ac3.output_rate(44100), Ac3.output_rate(96000), Opus.output_rate(44100), Aac.output_rate(192000)), (44100, 48000, 48000, 96000));
        assert_eq!((Ac3.default_bitrate(6), Ac3.default_bitrate(2), Eac3.default_bitrate(6), Eac3.default_bitrate(2)), (640, 448, 1024, 256));
        assert_eq!((Aac.default_bitrate(2), Aac.default_bitrate(6), Opus.default_bitrate(2), Opus.default_bitrate(6)), (256, 640, 192, 448));
        assert!(!Ac3.bitrates(6).contains(&32) && Ac3.bitrates(2).contains(&32) && Ac3.bitrates(6).contains(&640));
    }

    fn meta() -> ListMeta {
        ListMeta { fps_in: "25".into(), fps_out: "24000/1001".into(), pos: 12.5, video: None }
    }

    #[test]
    fn project_text_parses_back() {
        let edit = Edit { cuts: vec![2.0], resume: vec![2.0], head: None, tail: None, offsets: vec![0.25, -0.1], gaps: vec![GapFill { mode: GapMode::Repeat, fade: 0.01, crossfade: 0.3, repeat_crossfade: 0.02, repeats: 1 }], original_fx: Default::default(), pitch_cents: 0.0 };
        let stream = AudioStream { audio_index: 1, codec: "flac".into(), channels: 2, sample_rate: 48000, layout: String::new(), profile: String::new(), language: String::new(), title: String::new(), duration: None };
        let orig = AudioStream { audio_index: 2, ..stream.clone() };
        let job = Job { input: std::env::temp_dir().join("b.mkv"), stream, mode: StretchMode::Resample, factor: 25.0 / 24.0, edit: edit.clone(), output: "o.wav".into(), duration: None, original: Some((std::env::temp_dir().join("a.mkv"), orig)), fill_downmix: None, original_mix: None, settings: Settings::default(), frames: None, frame_based: false, fill_grid: None, frame_copy_fills: false };
        let p = crate::project::parse(&project_text(&job, &meta())).unwrap();
        assert_eq!(p.edit.cuts, edit.cuts);
        assert_eq!(p.edit.gaps, vec![GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.02, ..GapFill::default() }]);
        assert!(p.edit.offsets.iter().zip(&edit.offsets).all(|(a, b)| (a - b).abs() < 1e-12));
        assert_eq!((p.second.1, p.original.as_ref().map(|o| o.1)), (1, Some(2)));
        assert_eq!((p.stretch_mode, p.fps_in.as_str(), p.fps_out.as_str(), p.pos), (StretchMode::Resample, "25", "24000/1001", 12.5));
    }

    #[test]
    fn project_path_uses_the_project_extension() {
        let p = project_path(Path::new("/x/out.wav"), Path::new("/y/b.mkv"));
        assert_eq!(p, Path::new("/x").join(format!("b.{}", crate::project::PROJECT_EXT)));
    }

    #[test]
    fn project_text_has_only_the_project_data() {
        let edit = Edit { cuts: vec![2.0], resume: vec![2.0], head: None, tail: None, offsets: vec![0.0, -0.5], gaps: vec![GapFill { mode: GapMode::Silence, fade: 0.02, ..GapFill::default() }], original_fx: Default::default(), pitch_cents: 0.0 };
        let stream = AudioStream { audio_index: 0, codec: "flac".into(), channels: 2, sample_rate: 48000, layout: String::new(), profile: String::new(), language: String::new(), title: String::new(), duration: None };
        let job = Job { input: "a.mkv".into(), stream, mode: StretchMode::Untouched, factor: 1.0, edit, output: "o.wav".into(), duration: Some(10.0), original: None, fill_downmix: None, original_mix: None, settings: Settings::default(), frames: None, frame_based: false, fill_grid: None, frame_copy_fills: false };
        let text = project_text(&job, &meta());
        assert!(text.starts_with(crate::project::FIRST_LINE));
        assert!(text.ends_with("cut=2.0,        00:00:02.000s, 0.5,   silence, 0.02,\n"), "{text}");
        assert!(!text.contains("gaps:") && !text.contains("second track:"));
    }

    /// RMS of `seconds` of the file from `from` on, over all channels.
    fn rms(tools: &Tools, file: &Path, from: f64, seconds: f64) -> f64 {
        let out = ffmpeg::command(&tools.ffmpeg)
            .args(["-v", "error", "-ss", &from.to_string(), "-t", &seconds.to_string(), "-i"])
            .arg(file)
            .args(["-f", "f32le", "-"])
            .output()
            .unwrap();
        let v: Vec<f32> = out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        (v.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / v.len().max(1) as f64).sqrt()
    }

    #[test]
    fn export_fills_a_gap_from_the_original() {
        let dir = std::env::temp_dir().join(format!("hdsync-export-fill-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let Some((tools, input, stream)) = make_input(&dir) else {
            println!("skipped: ffmpeg not found");
            return;
        };
        // The second track is cut at 4 s and its right part starts 1 s later: a gap from 4 s to 5 s.
        let fill = GapFill { mode: GapMode::Original, crossfade: 0.2, ..GapFill::default() };
        let job = |original: Option<(PathBuf, AudioStream)>, name: &str| Job {
            input: input.clone(),
            stream: stream.clone(),
            mode: StretchMode::Untouched,
            factor: 1.0,
            edit: Edit { cuts: vec![4.0], resume: vec![4.0], head: None, tail: None, offsets: vec![0.0, -1.0], gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 },
            output: dir.join(name),
            duration: Some(10.0),
            original,
            fill_downmix: None,
            original_mix: None, settings: Settings::default(),
            frames: None,
            frame_based: false,
            fill_grid: None,
            frame_copy_fills: false,
        };
        export(&tools, job(Some((input.clone(), stream.clone())), "filled.wav"));
        let filled = rms(&tools, &dir.join("filled.wav"), 4.3, 0.6);
        assert!(filled > 0.08, "filled gap: {filled}");
        assert!(rms(&tools, &dir.join("filled.wav"), 1.0, 1.0) > 0.08);
        // Without an original the gap is silent.
        export(&tools, job(None, "silent.wav"));
        let silent = rms(&tools, &dir.join("silent.wav"), 4.3, 0.6);
        assert!(silent < 1e-4, "silent gap: {silent}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An empty directory of its own for one test.
    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hdsync-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The names of the files in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn same_file_sees_through_spellings_and_links() {
        let dir = test_dir("same-file");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let (a, b) = (dir.join("sub/a"), dir.join("sub/b"));
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&b, "x").unwrap();
        assert!(same_file(&a, &a));
        assert!(same_file(&a, &dir.join("sub/../sub/a")));
        assert!(!same_file(&a, &b));
        // Files that are not there.
        assert!(same_file(&dir.join("new"), &dir.join("new")));
        assert!(!same_file(&dir.join("new"), &a));
        #[cfg(unix)]
        {
            let link = dir.join("link");
            std::os::unix::fs::symlink(&a, &link).unwrap();
            assert!(same_file(&a, &link) && !same_file(&b, &link));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writing_over_an_opened_file_is_refused() {
        let dir = test_dir("refusal");
        let (second, original, video) = (dir.join("second.wav"), dir.join("original.wav"), dir.join("video.mkv"));
        for f in [&second, &original, &video] {
            std::fs::write(f, "x").unwrap();
        }
        let inputs = [second.as_path(), original.as_path(), video.as_path()];
        let (out, list) = (dir.join("out.wav"), dir.join("second.project"));
        assert!(!overwrites_input(&out, &list, &inputs));
        for f in inputs {
            assert!(overwrites_input(f, &list, &inputs), "output {f:?}");
            assert!(overwrites_input(&out, f, &inputs), "project file {f:?}");
        }
        assert!(overwrites_input(&list, &list, &inputs));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_temporary_leaves_existing_files_alone() {
        let dir = test_dir("temporary");
        let output = dir.join("out.wav");
        std::fs::write(dir.join("out.wav.hdsync-part"), "theirs").unwrap();
        let first = create_temporary(&output).unwrap();
        let second = create_temporary(&output).unwrap();
        assert_eq!((&first.0, &second.0), (&dir.join("out.wav.1.hdsync-part"), &dir.join("out.wav.2.hdsync-part")));
        drop((first, second));
        assert_eq!(names(&dir), ["out.wav.hdsync-part"]);
        assert_eq!(std::fs::read(dir.join("out.wav.hdsync-part")).unwrap(), b"theirs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_rename_keeps_the_finished_file() {
        let dir = test_dir("rename");
        // A directory with something in it cannot be replaced by a file.
        let output = dir.join("out.wav");
        std::fs::create_dir_all(output.join("inside")).unwrap();
        let temporary = create_temporary(&output).unwrap();
        let path = temporary.0.clone();
        std::fs::write(&path, "finished").unwrap();
        let error = temporary.rename_over(&output).unwrap_err();
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), b"finished");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A WAV export of the whole of `input` to `output`.
    fn whole_job(input: &Path, stream: &AudioStream, output: PathBuf) -> Job {
        Job { input: input.to_path_buf(), stream: stream.clone(), mode: StretchMode::Untouched, factor: 1.0, edit: Edit::new(0.0), output, duration: Some(10.0), original: None, fill_downmix: None, original_mix: None, settings: Settings::default(), frames: None, frame_based: false, fill_grid: None, frame_copy_fills: false }
    }

    #[test]
    fn an_existing_output_is_only_replaced_by_a_complete_export() {
        let dir = test_dir("export-replace");
        let Some((tools, input, stream)) = make_input(&dir) else {
            println!("skipped: ffmpeg not found");
            return;
        };
        let output = dir.join("out.wav");
        std::fs::write(&output, "old").unwrap();

        // Failed: the decoder cannot read its input.
        let broken = dir.join("broken.flac");
        std::fs::write(&broken, "not audio").unwrap();
        let running = start(&tools, whole_job(&broken, &stream, output.clone()), eframe::egui::Context::default()).unwrap();
        assert!(running.rx.recv_timeout(Duration::from_secs(120)).unwrap().is_err());
        assert_eq!(std::fs::read(&output).unwrap(), b"old");
        assert_eq!(names(&dir), ["broken.flac", "in.flac", "out.wav"]);

        // Cancelled in the encoding pass.
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        let state = (Arc::new(AtomicU32::new(1)), Arc::new(Mutex::new(None)));
        let result = run(&tools, None, &[], &whole_job(&input, &stream, output.clone()), 6, &progress, &state);
        assert_eq!(result.unwrap_err(), "cancelled");
        assert_eq!(std::fs::read(&output).unwrap(), b"old");
        assert_eq!(names(&dir), ["broken.flac", "in.flac", "out.wav"]);

        // Successful.
        export(&tools, whole_job(&input, &stream, output.clone()));
        assert_eq!(names(&dir), ["broken.flac", "in.flac", "out.wav"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dolby_matrices() {
        assert_eq!(dolby_pan("5.1", 2).unwrap(), "pan=stereo|FL=FL+0.7071*FC+0.7071*BL|FR=FR+0.7071*FC+0.7071*BR");
        assert_eq!(dolby_pan("5.1(side)", 2).unwrap(), "pan=stereo|FL=FL+0.7071*FC+0.7071*SL|FR=FR+0.7071*FC+0.7071*SR");
        assert_eq!(
            dolby_pan("7.1", 2).unwrap(),
            "pan=stereo|FL=FL+0.7071*FC+0.7071*SL+0.7071*BL|FR=FR+0.7071*FC+0.7071*SR+0.7071*BR"
        );
        assert_eq!(
            dolby_pan("7.1", 6).unwrap(),
            "pan=5.1(side)|FL=FL|FR=FR|FC=FC|LFE=LFE|SL=0.7071*SL+0.7071*BL|SR=0.7071*SR+0.7071*BR"
        );
        assert_eq!(dolby_pan("5.1", 1).unwrap(), "pan=mono|FC=0.5*FL+0.7071*FC+0.35355*BL+0.5*FR+0.35355*BR");
        assert_eq!(dolby_pan("stereo", 1).unwrap(), "pan=mono|FC=0.5*FL+0.5*FR");
        assert_eq!(dolby_pan("stereo", 6).unwrap(), "pan=5.1(side)|FL=FL|FR=FR");
        assert_eq!(dolby_pan("stereo", 8).unwrap(), "pan=7.1|FL=FL|FR=FR");
        assert_eq!(dolby_pan("quad", 2), None);
        assert_eq!(dolby_pan("", 2), None);
        assert_eq!(dolby_pan("5.1", 8), None);
        assert_eq!(dolby_pan("5.1", 3), None);
    }

    #[test]
    fn expected_length_follows_the_tail_and_the_shifted_segments() {
        let plain = Edit::new(0.0);
        assert_eq!(expected_frames(&plain, 10.0, 1000), 10_000);
        let mut e = Edit::new(0.0);
        e.split(2.0, 0.01, GapFill::default()).unwrap();
        e.split(4.0, 0.01, GapFill::default()).unwrap();
        // Deleting the middle segment with shift: 2 s shorter; without: the same length.
        let mut closed = e.clone();
        closed.delete_segment(1, true, 10.0).unwrap();
        assert_eq!(expected_frames(&closed, 10.0, 1000), 8_000);
        let mut open = e.clone();
        open.delete_segment(1, false, 10.0).unwrap();
        assert_eq!(expected_frames(&open, 10.0, 1000), 10_000);
        // The last one: the output ends at the tail (4 s), but not after the end of the track.
        let mut last = e.clone();
        last.delete_segment(2, true, 10.0).unwrap();
        assert_eq!(expected_frames(&last, 10.0, 1000), 4_000);
        assert_eq!(expected_frames(&last, 3.0, 1000), 3_000);
        // The first one with shift: 2 s shorter.
        let mut first = e.clone();
        first.delete_segment(0, true, 10.0).unwrap();
        assert_eq!(expected_frames(&first, 10.0, 1000), 8_000);
    }
}
