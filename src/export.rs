//! Export: decodes the second track at full quality with ffmpeg, stretches it
//! with sox (`speed` for Resample, `tempo` for Time-stretch, nothing for
//! Untouched), applies the segments (to every channel) and writes a pcm_s24le WAV with ffmpeg.

use crate::config::StretchMode;
use crate::cut::{self, Edit, Progress};
use crate::ffmpeg::{self, AudioStream, Tools};
use crossbeam_channel::Receiver;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Stdio};
use std::sync::{Arc, Mutex};
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;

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
}

pub struct Running {
    pub output: PathBuf,
    /// When the export started (for the ETA).
    pub started: std::time::Instant,
    pub progress: Arc<Progress>,
    /// Expected number of output frames (0 if unknown).
    pub estimate: u64,
    pub rx: Receiver<Result<f64, String>>,
}

impl Running {
    pub fn fraction(&self) -> Option<f32> {
        (self.estimate > 0).then(|| (self.progress.frames.load(Ordering::Relaxed) as f64 / self.estimate as f64).min(1.0) as f32)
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
}

/// Text of the project file (see `project_file.md`).
pub fn project_text(job: &Job, meta: &ListMeta) -> String {
    crate::project::write(&crate::project::Project {
        original: job.original.as_ref().map(|(p, st)| (p.clone(), st.audio_index)),
        second: (job.input.clone(), job.stream.audio_index),
        stretch_mode: job.mode,
        fps_in: meta.fps_in.clone(),
        fps_out: meta.fps_out.clone(),
        pos: meta.pos,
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
struct Proc {
    name: &'static str,
    child: Child,
    stderr: Option<JoinHandle<String>>,
}

impl Proc {
    fn new(name: &'static str, mut child: Child) -> Self {
        let stderr = stderr_reader(child.stderr.take());
        Self { name, child, stderr }
    }

    /// Waits; an error carries the last line ffmpeg or sox printed.
    fn finish(mut self) -> Result<(), String> {
        let status = self.child.wait().map_err(|e| format!("{}: {e}", self.name))?;
        let text = self.stderr.take().and_then(|h| h.join().ok()).unwrap_or_default();
        if status.success() {
            Ok(())
        } else {
            let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("failed").trim().to_owned();
            Err(format!("{}: {last}", self.name))
        }
    }

    fn kill(mut self) {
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

fn spawn(name: &'static str, cmd: &mut std::process::Command) -> Result<Proc, String> {
    cmd.spawn().map(|c| Proc::new(name, c)).map_err(|e| format!("cannot run {name}: {e}"))
}

/// Starts the export on a thread. The result is the length of the written file in seconds.
pub fn start(tools: &Tools, job: Job, ctx: eframe::egui::Context) -> Result<Running, String> {
    let rate = job.stream.sample_rate;
    let channels = job.stream.channels as usize;
    if channels == 0 || rate == 0 {
        return Err("the second track's channel count or sample rate is unknown".into());
    }
    let stretch = match job.mode {
        StretchMode::Resample => Some("speed"),
        StretchMode::TimeStretch => Some("tempo"),
        StretchMode::Untouched => None,
    };
    let sox = match (stretch, &tools.sox) {
        (Some(_), None) => return Err("sox was not found: put it next to ffmpeg or pitchcompare, or add it to PATH".into()),
        (_, sox) => sox.clone(),
    };
    if stretch.is_some() && !(job.factor.is_finite() && job.factor > 0.0) {
        return Err("the frame rates are not valid".into());
    }
    let speed = if stretch.is_some() { job.factor } else { 1.0 };
    let estimate = job
        .duration
        .map(|d| (d / speed * rate as f64 - (job.edit.offsets.last().copied().unwrap_or(0.0) * rate as f64).round()).max(0.0) as u64)
        .unwrap_or(0);
    let progress = Arc::new(Progress::default());
    let (tx, rx) = crossbeam_channel::bounded(1);
    let tools = tools.clone();
    let output = job.output.clone();
    let prog = progress.clone();
    std::thread::spawn(move || {
        let result = run(&tools, sox.as_deref(), stretch, &job, channels, &prog);
        if result.is_err() {
            let _ = std::fs::remove_file(&job.output);
        }
        let _ = tx.send(result.map(|frames| frames as f64 / rate as f64));
        ctx.request_repaint();
    });
    Ok(Running { output, started: std::time::Instant::now(), progress, estimate, rx })
}

fn run(tools: &Tools, sox: Option<&Path>, stretch: Option<&str>, job: &Job, channels: usize, progress: &Progress) -> Result<u64, String> {
    let rate = job.stream.sample_rate;
    // Decoder: the chosen stream at full rate, all channels, no dynamic range compression.
    let mut dec = ffmpeg::command(&tools.ffmpeg);
    dec.args(["-nostdin", "-hide_banner", "-v", "error"]);
    if matches!(job.stream.codec.as_str(), "ac3" | "eac3") {
        dec.args(["-drc_scale", "0"]);
    }
    dec.arg("-i").arg(&job.input);
    dec.args(["-map", &format!("0:a:{}", job.stream.audio_index), "-vn", "-sn", "-dn"]);
    if stretch.is_some() {
        dec.args(["-f", "sox", "-"]);
    } else {
        dec.args(["-c:a", "pcm_f32le", "-f", "f32le", "-"]);
    }
    dec.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut procs: Vec<Proc> = Vec::new();
    let mut decoder = spawn("ffmpeg (decoding)", &mut dec)?;
    let dec_out = decoder.child.stdout.take().unwrap();
    procs.push(decoder);

    // sox: the same as `sox -p ... speed|tempo factor`, but writing 32-bit float.
    let source: Box<dyn Read + Send> = match (stretch, sox) {
        (Some(effect), Some(sox)) => {
            let mut cmd = ffmpeg::command(sox);
            cmd.args(["-V1", "-t", "sox", "-"])
                .args(["-t", "raw", "-e", "floating-point", "-b", "32", "-L", "-r", &rate.to_string(), "-c", &channels.to_string(), "-"])
                .args([effect, &format!("{:.15}", job.factor)])
                .stdin(Stdio::from(dec_out))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut p = match spawn("sox", &mut cmd) {
                Ok(p) => p,
                Err(e) => {
                    procs.into_iter().for_each(Proc::kill);
                    return Err(e);
                }
            };
            let out = p.child.stdout.take().unwrap();
            procs.push(p);
            Box::new(out)
        }
        _ => Box::new(dec_out),
    };

    // Encoder: 24-bit WAV (RF64 when it gets over 4 GB), with the original channel layout.
    let mut enc = ffmpeg::command(&tools.ffmpeg);
    enc.args(["-hide_banner", "-v", "error", "-y", "-f", "f32le", "-ar", &rate.to_string(), "-ac", &channels.to_string()]);
    if !job.stream.layout.is_empty() {
        enc.args(["-ch_layout", &job.stream.layout]);
    }
    enc.args(["-i", "-", "-c:a", "pcm_s24le", "-rf64", "auto", "-f", "wav"]).arg(&job.output);
    enc.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut encoder = match spawn("ffmpeg (encoding)", &mut enc) {
        Ok(p) => p,
        Err(e) => {
            procs.into_iter().for_each(Proc::kill);
            return Err(e);
        }
    };
    let mut enc_in = encoder.child.stdin.take().unwrap();

    // The original track at the export's rate and channels, for the gaps filled from it.
    let mut orig_proc: Option<Proc> = None;
    let mut original: Option<Box<dyn Read + Send>> = None;
    let mut orig_keep = None;
    if let (Some((path, stream)), true) = (&job.original, job.edit.joins().iter().any(|j| j.fill_range().is_some())) {
        let mut cmd = ffmpeg::command(&tools.ffmpeg);
        cmd.args(["-nostdin", "-hide_banner", "-v", "error"]);
        if matches!(stream.codec.as_str(), "ac3" | "eac3") {
            cmd.args(["-drc_scale", "0"]);
        }
        cmd.arg("-i").arg(path);
        cmd.args(["-map", &format!("0:a:{}", stream.audio_index), "-vn", "-sn", "-dn", "-ar", &rate.to_string(), "-ac", &channels.to_string()]);
        if !job.stream.layout.is_empty() {
            cmd.args(["-ch_layout", &job.stream.layout]);
        }
        cmd.args(["-c:a", "pcm_f32le", "-f", "f32le", "-"]).stdout(Stdio::piped()).stderr(Stdio::piped());
        match spawn("ffmpeg (decoding the original)", &mut cmd) {
            Ok(mut p) => {
                // One handle goes to the cutter, one stays here so the pipe stays open until the end.
                let out = Arc::new(Mutex::new(p.child.stdout.take().unwrap()));
                original = Some(Box::new(SharedPipe(out.clone())));
                orig_keep = Some(out);
                orig_proc = Some(p);
            }
            Err(e) => {
                procs.into_iter().for_each(Proc::kill);
                encoder.kill();
                return Err(e);
            }
        }
    }

    let result = cut::render(&job.edit, rate, channels, source, original, &mut enc_in, progress);
    drop(enc_in);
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
                    encoder.kill();
                    return Err(p.finish().err().unwrap_or_else(|| "failed".into()));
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
            if let Err(e) = encoder.finish() {
                first_err.get_or_insert(e);
            }
            match first_err {
                Some(e) => Err(e),
                None => Ok(frames),
            }
        }
        Err(e) => {
            procs.into_iter().for_each(Proc::kill);
            drop(orig_keep);
            if let Some(p) = orig_proc.take() {
                p.kill();
            }
            if progress.cancel.load(Ordering::Relaxed) {
                encoder.kill();
                return Err("cancelled".into());
            }
            // A broken pipe usually means the encoder failed: report its message.
            match encoder.finish() {
                Err(enc_err) => Err(enc_err),
                Ok(()) => Err(format!("export: {e}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::{GapFill, GapMode};
    use std::time::{Duration, Instant};

    /// A 10 s 5.1 test signal made with ffmpeg, or None when ffmpeg is missing.
    fn make_input(dir: &Path) -> Option<(Tools, PathBuf, AudioStream)> {
        let tools = ffmpeg::locate("")?;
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

    fn export(tools: &Tools, job: Job) -> f64 {
        let output = job.output.clone();
        let running = start(tools, job, eframe::egui::Context::default()).unwrap();
        let t = Instant::now();
        let seconds = loop {
            if let Ok(r) = running.rx.try_recv() {
                break r.unwrap();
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
        let dir = std::env::temp_dir().join(format!("pitchcompare-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let Some((tools, input, stream)) = make_input(&dir) else {
            println!("skipped: ffmpeg not found");
            return;
        };
        let edit = Edit { cuts: vec![4.0], offsets: vec![-0.1, 0.25], gaps: vec![GapFill::default()] };
        let job = Job { input: input.clone(), stream: stream.clone(), mode: StretchMode::Untouched, factor: 1.0, edit, output: dir.join("untouched.wav"), duration: Some(10.0), original: None };
        let seconds = export(&tools, job);
        assert_eq!((seconds * 48000.0).round() as i64, 480_000 - 12_000);

        if tools.sox.is_some() {
            let factor = (24000.0 / 1001.0) / 25.0;
            let edit = Edit { cuts: vec![5.0], offsets: vec![0.5, 0.2], gaps: vec![GapFill::default()] };
            let job = Job { input, stream, mode: StretchMode::Resample, factor, edit, output: dir.join("resample.wav"), duration: Some(10.0), original: None };
            let seconds = export(&tools, job);
            assert!((seconds - (10.0 / factor - 0.2)).abs() < 0.002, "{seconds}");
        } else {
            println!("sox not found: stretching not tested");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn meta() -> ListMeta {
        ListMeta { fps_in: "25".into(), fps_out: "24000/1001".into(), pos: 12.5 }
    }

    #[test]
    fn project_text_parses_back() {
        let edit = Edit { cuts: vec![2.0], offsets: vec![0.25, -0.1], gaps: vec![GapFill { mode: GapMode::Repeat, fade: 0.01, crossfade: 0.3, level_db: -2.0 }] };
        let stream = AudioStream { audio_index: 1, codec: "flac".into(), channels: 2, sample_rate: 48000, layout: String::new(), language: String::new(), title: String::new(), duration: None };
        let orig = AudioStream { audio_index: 2, ..stream.clone() };
        let job = Job { input: std::env::temp_dir().join("b.mkv"), stream, mode: StretchMode::Resample, factor: 25.0 / 24.0, edit: edit.clone(), output: "o.wav".into(), duration: None, original: Some((std::env::temp_dir().join("a.mkv"), orig)) };
        let p = crate::project::parse(&project_text(&job, &meta())).unwrap();
        assert_eq!(p.edit.cuts, edit.cuts);
        assert_eq!(p.edit.gaps, vec![GapFill { mode: GapMode::Repeat, ..GapFill::default() }]);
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
        let edit = Edit { cuts: vec![2.0], offsets: vec![0.0, -0.5], gaps: vec![GapFill { mode: GapMode::Silence, fade: 0.02, ..GapFill::default() }] };
        let stream = AudioStream { audio_index: 0, codec: "flac".into(), channels: 2, sample_rate: 48000, layout: String::new(), language: String::new(), title: String::new(), duration: None };
        let job = Job { input: "a.mkv".into(), stream, mode: StretchMode::Untouched, factor: 1.0, edit, output: "o.wav".into(), duration: Some(10.0), original: None };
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
        let dir = std::env::temp_dir().join(format!("pitchcompare-export-fill-{}", std::process::id()));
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
            edit: Edit { cuts: vec![4.0], offsets: vec![0.0, -1.0], gaps: vec![fill] },
            output: dir.join(name),
            duration: Some(10.0),
            original,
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
}
