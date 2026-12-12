//! Finding and running ffmpeg / ffprobe.

use crate::config::ToolsMode;
use crate::tools;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    /// sox, used by the export to stretch the second track; optional.
    pub sox: Option<PathBuf>,
}

impl Tools {
    /// Whether the whole set (ffmpeg, ffprobe and sox) is there.
    pub fn complete(&self) -> bool {
        self.sox.is_some()
    }
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

fn works(path: &Path) -> bool {
    works_with(path, "-version")
}

fn works_with(path: &Path, arg: &str) -> bool {
    command(path)
        .arg(arg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Whether `path` is a sox that runs (`--version`).
pub fn sox_works(path: &Path) -> bool {
    works_with(path, "--version")
}

/// The first ffmpeg of `candidates` that runs together with an ffprobe next to it.
fn first_working(candidates: Vec<PathBuf>) -> Option<(PathBuf, PathBuf)> {
    for ffmpeg in candidates {
        if !works(&ffmpeg) {
            continue;
        }
        let ffprobe = match ffmpeg.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(dir) => dir.join(exe_name("ffprobe")),
            None => PathBuf::from(exe_name("ffprobe")),
        };
        if works(&ffprobe) {
            return Some((ffmpeg, ffprobe));
        }
    }
    None
}

/// Looks for ffmpeg (and ffprobe next to it, and sox) as the mode says:
/// - `Auto`: the tools folder (where Tools setup saves them), the folder of the program, PATH,
///   then the usual Homebrew folders (macOS apps don't get the shell's PATH).
/// - `Manual`: ffmpeg only at `ffmpeg_path` (a folder or ffmpeg's file; empty: nothing is found).
///   sox at `sox_path` (a folder or sox's file) or, if that is empty, searched as in `Auto`
///   (also next to ffmpeg).
/// - `Downloaded`: ffmpeg, ffprobe and sox only in the tools folder.
pub fn locate(mode: ToolsMode, ffmpeg_path: &str, sox_path: &str) -> Option<Tools> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    match mode {
        ToolsMode::Manual => {
            let configured = ffmpeg_path.trim();
            if configured.is_empty() {
                return None;
            }
            let p = PathBuf::from(configured);
            candidates.push(if p.is_dir() { p.join(exe_name("ffmpeg")) } else { p });
        }
        ToolsMode::Downloaded => {
            candidates.extend(tools::tools_dir().map(|d| d.join(exe_name("ffmpeg"))));
        }
        ToolsMode::Auto => {
            // The tools folder, then the folder of the program.
            for dir in tools::search_dirs("") {
                candidates.push(dir.join(exe_name("ffmpeg")));
            }
            candidates.push(PathBuf::from(exe_name("ffmpeg")));
            for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
                candidates.push(Path::new(dir).join("ffmpeg"));
            }
        }
    }
    let (ffmpeg, ffprobe) = first_working(candidates)?;
    let sox = match mode {
        ToolsMode::Auto => locate_sox("", ffmpeg.parent()),
        ToolsMode::Downloaded => tools::tools_dir().map(|d| d.join(exe_name("sox"))).filter(|p| sox_works(p)),
        ToolsMode::Manual => {
            let configured = sox_path.trim();
            if configured.is_empty() {
                locate_sox("", ffmpeg.parent())
            } else {
                let p = PathBuf::from(configured);
                Some(if p.is_dir() { p.join(exe_name("sox")) } else { p }).filter(|p| sox_works(p))
            }
        }
    };
    Some(Tools { ffmpeg, ffprobe, sox })
}

/// Looks for sox: the configured folder, the tools folder, the folder of the program, next to
/// ffmpeg, then PATH and the Homebrew folders.
fn locate_sox(configured: &str, ffmpeg_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = tools::search_dirs(configured).into_iter().map(|d| d.join(exe_name("sox"))).collect();
    if let Some(dir) = ffmpeg_dir.filter(|d| !d.as_os_str().is_empty()) {
        candidates.push(dir.join(exe_name("sox")));
    }
    candidates.push(PathBuf::from(exe_name("sox")));
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        candidates.push(Path::new(dir).join("sox"));
    }
    candidates.into_iter().find(|p| sox_works(p))
}

/// A command that never opens a console window on Windows.
pub fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[derive(Clone, Debug)]
pub struct AudioStream {
    /// Position among the audio streams (for `-map 0:a:N`).
    pub audio_index: usize,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub layout: String,
    /// ffprobe's profile ("DTS-HD MA", "Main", ...), empty if none.
    pub profile: String,
    pub language: String,
    pub title: String,
    /// Seconds, if ffprobe could tell.
    pub duration: Option<f64>,
}

impl AudioStream {
    /// `E-AC-3 · 5.1 · 48 kHz`
    pub fn summary(&self) -> String {
        format!("{} \u{b7} {} \u{b7} {}", codec_label(&self.codec, &self.profile), layout_label(&self.layout, self.channels), khz_label(self.sample_rate))
    }

    /// The summary with the language and title, for the stream picker and messages.
    pub fn describe(&self) -> String {
        let mut s = self.summary();
        if !self.language.is_empty() {
            s += &format!(" [{}]", self.language);
        }
        if !self.title.is_empty() {
            s += &format!(" \"{}\"", self.title);
        }
        s
    }
}

/// Readable codec name; the DTS profile (DTS-HD MA, DTS:X, ...) is used when ffprobe gives one.
pub fn codec_label(codec: &str, profile: &str) -> String {
    let p = profile.to_ascii_lowercase();
    match codec {
        "dts" | "dca" => {
            if p.contains("dts:x") || p.contains("dts-x") {
                "DTS:X".into()
            } else if p.contains("ma") && p.contains("hd") {
                "DTS-HD MA".into()
            } else if p.contains("hra") || p.contains("high resolution") {
                "DTS-HD HRA".into()
            } else {
                "DTS".into()
            }
        }
        "eac3" => "E-AC-3".into(),
        "ac3" => "AC-3".into(),
        "truehd" => "TrueHD".into(),
        "mlp" => "MLP".into(),
        "flac" => "FLAC".into(),
        "alac" => "ALAC".into(),
        "aac" => "AAC".into(),
        "opus" => "Opus".into(),
        "vorbis" => "Vorbis".into(),
        "mp3" => "MP3".into(),
        "mp2" => "MP2".into(),
        "pcm_s16le" | "pcm_s16be" => "PCM 16-bit".into(),
        "pcm_s24le" | "pcm_s24be" => "PCM 24-bit".into(),
        "pcm_s32le" | "pcm_s32be" => "PCM 32-bit".into(),
        "pcm_f32le" | "pcm_f32be" => "PCM 32-bit float".into(),
        "pcm_f64le" | "pcm_f64be" => "PCM 64-bit float".into(),
        "pcm_u8" => "PCM 8-bit".into(),
        other => other.to_owned(),
    }
}

/// ffmpeg's layout name without the "(side)" / "(back)" / "(wide)" suffix; "N ch" if unknown.
pub fn layout_label(layout: &str, channels: u32) -> String {
    if layout.is_empty() {
        return format!("{channels} ch");
    }
    match layout.find('(') {
        Some(i) if i > 0 => layout[..i].to_owned(),
        _ => layout.to_owned(),
    }
}

/// `48 kHz`, `44.1 kHz`, `22.05 kHz`.
pub fn khz_label(rate: u32) -> String {
    let mut n = format!("{:.3}", rate as f64 / 1000.0);
    while n.ends_with('0') {
        n.pop();
    }
    if n.ends_with('.') {
        n.pop();
    }
    format!("{n} kHz")
}

fn parse_hms(text: &str) -> Option<f64> {
    let mut total = 0.0;
    for part in text.trim().split(':') {
        total = total * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(total)
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

pub fn probe(tools: &Tools, file: &Path) -> Result<Vec<AudioStream>, String> {
    let out = command(&tools.ffprobe)
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams", "-select_streams", "a"])
        .arg(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run ffprobe: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().last().unwrap_or("ffprobe failed").to_owned());
    }
    let json: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("ffprobe output: {e}"))?;
    let format_duration = json["format"]["duration"].as_str().and_then(|s| s.parse::<f64>().ok());
    let mut streams = Vec::new();
    for (i, s) in json["streams"].as_array().into_iter().flatten().enumerate() {
        let tags = &s["tags"];
        let tag = |k: &str| {
            tags.get(k)
                .or_else(|| tags.get(k.to_uppercase()))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let duration = num(&s["duration"])
            .or_else(|| tags.get("DURATION").and_then(Value::as_str).and_then(parse_hms))
            .or(format_duration)
            .filter(|d| d.is_finite() && *d > 0.0);
        streams.push(AudioStream {
            audio_index: i,
            codec: s["codec_name"].as_str().unwrap_or("?").to_owned(),
            sample_rate: num(&s["sample_rate"]).unwrap_or(48000.0) as u32,
            channels: s["channels"].as_u64().unwrap_or(0) as u32,
            layout: s["channel_layout"].as_str().unwrap_or("").to_owned(),
            profile: s["profile"].as_str().unwrap_or("").to_owned(),
            language: tag("language"),
            title: tag("title"),
            duration,
        });
    }
    if streams.is_empty() {
        return Err("no audio stream in this file".into());
    }
    Ok(streams)
}

#[cfg(test)]
mod label_tests {
    use super::*;

    #[test]
    fn codec_names() {
        assert_eq!(codec_label("eac3", ""), "E-AC-3");
        assert_eq!(codec_label("pcm_s24le", ""), "PCM 24-bit");
        assert_eq!(codec_label("pcm_f32be", ""), "PCM 32-bit float");
        assert_eq!(codec_label("dts", "DTS-HD MA"), "DTS-HD MA");
        assert_eq!(codec_label("dts", "DTS-HD HRA"), "DTS-HD HRA");
        assert_eq!(codec_label("dts", "DTS:X"), "DTS:X");
        assert_eq!(codec_label("dts", "DTS:X MA"), "DTS:X");
        assert_eq!(codec_label("dts", "DTS"), "DTS");
        assert_eq!(codec_label("wavpack", ""), "wavpack");
    }

    #[test]
    fn layouts() {
        assert_eq!(layout_label("5.1(side)", 6), "5.1");
        assert_eq!(layout_label("7.1(wide)", 8), "7.1");
        assert_eq!(layout_label("stereo", 2), "stereo");
        assert_eq!(layout_label("", 6), "6 ch");
    }

    #[test]
    fn khz() {
        assert_eq!(khz_label(48000), "48 kHz");
        assert_eq!(khz_label(44100), "44.1 kHz");
        assert_eq!(khz_label(96000), "96 kHz");
        assert_eq!(khz_label(22050), "22.05 kHz");
    }
}
