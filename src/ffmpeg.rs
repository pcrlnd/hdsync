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
    pub language: String,
    pub title: String,
    /// Seconds, if ffprobe could tell.
    pub duration: Option<f64>,
}

impl AudioStream {
    pub fn describe(&self) -> String {
        let mut s = format!("{} {} Hz", self.codec, self.sample_rate);
        if self.layout.is_empty() {
            s += &format!(" {}ch", self.channels);
        } else {
            s += &format!(" {}", self.layout);
        }
        if !self.language.is_empty() {
            s += &format!(" [{}]", self.language);
        }
        if !self.title.is_empty() {
            s += &format!(" \"{}\"", self.title);
        }
        s
    }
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
