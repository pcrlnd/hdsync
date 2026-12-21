//! Frame-based export of a compressed second track (AC-3, E-AC-3, AAC-LC, see `frames.rs`): the output is the raw
//! stream (`.ac3`, `.eac3`, ADTS `.aac`) in which every frame the plan (`frames::plan`) marks as a copy is the
//! source's frame byte for byte, and only the frames that cannot be copied (gaps, crossfades, fills, the frames next
//! to hard cuts, silence before a delayed start) are encoded with ffmpeg from the audio the normal export renders.
//!
//! The rendering is the normal export's pipeline (decoder, `cut::render` with the original's fills) with a sink that
//! keeps only the audio around the runs of re-encoded frames and feeds it to one ffmpeg encoder per run. The encoder
//! gets two frames more audio on each side of its run (`PRE_ROLL`: the first frames of a stream are not reconstructed
//! completely, and the frames next to the run are copies that overlap with it) and is started `delay` samples later
//! than the run's pre-roll begins, so that the encoded frame `j` decodes to the timeline `[(first - PRE_ROLL + j) * d, ..)`.
//!
//! The header fields of the encoded frames are set to the source's (dialnorm, mix levels, ...); ffmpeg cannot write the
//! dynamic range words of AC-3 and E-AC-3, so the frames it encodes carry none. When the output would start with an
//! encoded frame of silence (a delayed start) that frame is a quiet frame of the file instead, so the file's own
//! stream header is the first one.

use crate::cut::{Edit, Progress};
use crate::export::{self, Job, PipeError, Proc, spawn};
use crate::ffmpeg::{self, Tools};
use crate::frames::{AdtsHeader, DolbyHeader, FrameAction, FrameCodec, FrameGrid, parse_adts, parse_dolby, plan, plan_spans, split_frames};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;

/// Frames of audio before and after a run of encoded frames that are encoded too and thrown away.
pub const PRE_ROLL: usize = 2;

/// The encoder delay of ffmpeg's AC-3, E-AC-3 and AAC encoders (raw stream, decoded again) in samples: the encoded
/// audio comes back this many samples later (`the_encoder_delays_are_what_the_constants_say` measures it).
pub const AC3_DELAY: i64 = 256;
pub const EAC3_DELAY: i64 = 256;
pub const AAC_DELAY: i64 = 1024;

fn encoder_delay(codec: FrameCodec) -> i64 {
    match codec {
        FrameCodec::Ac3 => AC3_DELAY,
        FrameCodec::Eac3 => EAC3_DELAY,
        FrameCodec::Aac => AAC_DELAY,
    }
}

/// A frame whose audio stays at or below this level (dBFS, peak over all channels) counts as silence.
const QUIET_DB: f64 = -90.0;

/// The stages of the export, as the progress bar labels them (the index is stored in the stage counter).
pub const STAGES: [&str; 4] = ["Reading the frames", "Looking for a quiet first frame", "Encoding the changed frames", "Writing"];
pub const STAGE_READING: u32 = 0;
pub const STAGE_QUIET: u32 = 1;
pub const STAGE_ENCODING: u32 = 2;
pub const STAGE_WRITING: u32 = 3;

/// The note for AC-3 and E-AC-3.
pub const DRC_NOTE: &str = "Re-encoded frames carry no DRC (ffmpeg cannot write it)";

// ------------------------------------------------------------------------------------------------ report

/// Where the output's first frame comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum FirstFrame {
    /// The plan's first frame was kept (a copy, or it is not silent and encoded).
    AsPlanned,
    /// Silence at the start: a frame of the file instead. `frame` is its index in the stream, `peak_db` the peak
    /// over its whole support, `quiet` whether it is at or below -90 dBFS (else the quietest frame there is).
    Replaced { frame: usize, peak_db: f64, quiet: bool },
}

/// What a frame-based export did.
#[derive(Clone, Debug)]
pub struct Report {
    pub codec: FrameCodec,
    /// Length of the written stream.
    pub seconds: f64,
    pub total: usize,
    pub copied: usize,
    pub encoded: usize,
    pub first: FirstFrame,
    /// Header fields of the encoded frames that differ from the source's (not the dynamic range words).
    pub diffs: Vec<String>,
}

impl Report {
    /// The lines of the result (for the log and the message).
    pub fn lines(&self) -> Vec<String> {
        let pct = |n: usize| if self.total == 0 { 0.0 } else { 100.0 * n as f64 / self.total as f64 };
        let mut v = vec![format!(
            "Frame-based export: {} frames, {} copied ({:.1}%), {} re-encoded ({:.1}%)",
            self.total,
            self.copied,
            pct(self.copied),
            self.encoded,
            pct(self.encoded)
        )];
        v.push(match &self.first {
            FirstFrame::AsPlanned => "First frame: copied as planned".to_owned(),
            FirstFrame::Replaced { frame, peak_db, quiet } => format!(
                "First frame: frame {frame} of the file ({}, peak {})",
                if *quiet { "quiet" } else { "the quietest there is" },
                if peak_db.is_finite() { format!("{peak_db:.1} dBFS") } else { "digital silence".to_owned() }
            ),
        });
        if self.encoded == 0 {
            v.push("No frame was encoded".to_owned());
        } else if self.diffs.is_empty() {
            v.push(if self.codec == FrameCodec::Aac { "Headers of the encoded frames are identical".to_owned() } else { "Headers identical except DRC".to_owned() });
        } else {
            v.push("Header differences of the encoded frames (source -> encoded):".to_owned());
            v.extend(self.diffs.iter().map(|d| format!("  {d}")));
        }
        if self.codec != FrameCodec::Aac && self.encoded > 0 {
            v.push(DRC_NOTE.to_owned());
        }
        v
    }
}

// ------------------------------------------------------------------------------------------------ helpers

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// A file that is deleted when this is dropped (unless it was kept).
struct Scratch {
    path: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn to_db(x: f32) -> f64 {
    if x > 0.0 { 20.0 * (x as f64).log10() } else { f64::NEG_INFINITY }
}

/// The elementary stream of the second track, copied (not decoded) into `dest`.
fn extract(tools: &Tools, job: &Job, codec: FrameCodec, dest: &Path, progress: &Progress) -> Result<(), String> {
    let mut cmd = ffmpeg::command(&tools.ffmpeg);
    cmd.args(["-nostdin", "-hide_banner", "-v", "error", "-y", "-i"]).arg(&job.input);
    cmd.args(["-map", &format!("0:a:{}", job.stream.audio_index), "-vn", "-sn", "-dn", "-c", "copy", "-f", codec.muxer()]).arg(dest);
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    let mut p = spawn("ffmpeg (reading the frames)", &mut cmd)?;
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            p.kill();
            return Err("cancelled".into());
        }
        match p.child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            Err(e) => {
                p.kill();
                return Err(format!("ffmpeg (reading the frames): {e}"));
            }
        }
    }
    p.finish()
}

/// The timeline time from which anything of the edit can be heard (infinite if never): the segments from where they
/// start and where the source starts (`u = 0`), the fills and repeats from their first sample.
fn audible_from(edit: &Edit) -> f64 {
    let mut lo = f64::INFINITY;
    for k in 0..edit.len() {
        lo = lo.min(edit.span(k).0.max(-edit.offsets[k]));
    }
    for j in edit.joins() {
        for r in [j.fill_range(), j.repeat_range()].into_iter().flatten() {
            lo = lo.min(r.0);
        }
    }
    lo
}

// ------------------------------------------------------------------------------------------------ the first frame

struct Quiet {
    frame: usize,
    peak: f32,
    quiet: bool,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    peak: f32,
    head_peak: f32,
    sq: f64,
    head_sq: f64,
}

/// Looks through the decoded second track (the way the app decodes it, `u = 0` is the first sample) for the first
/// stream frame whose support (its slot and the overlap into the next one) stays at or below `QUIET_DB`; if there is
/// none, the frame with the lowest RMS over all channels (the earliest of equals). Only frames from `u = 0` on.
fn find_quiet_frame(tools: &Tools, job: &Job, grid: &FrameGrid, frames: usize, progress: &Progress) -> Result<Quiet, String> {
    let ch = job.stream.channels as usize;
    let (s, ov) = (grid.samples as usize, grid.codec.overlap_samples() as usize);
    let ps = (grid.phase * grid.rate as f64).round() as usize;
    let threshold = 10f32.powf(QUIET_DB as f32 / 20.0);
    let mut cmd = ffmpeg::command(&tools.ffmpeg);
    cmd.args(["-nostdin", "-hide_banner", "-v", "error", "-drc_scale", "0", "-i"]).arg(&job.input);
    cmd.args(["-map", &format!("0:a:{}", job.stream.audio_index), "-vn", "-sn", "-dn", "-c:a", "pcm_f32le", "-f", "f32le", "-"]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut p = spawn("ffmpeg (decoding)", &mut cmd)?;
    let mut out = p.child.stdout.take().unwrap();

    let mut slots: Vec<Slot> = Vec::new();
    let mut pos = 0usize;
    let mut evaluated = 0usize;
    let mut best: Option<(f64, usize, f32)> = None;
    // Looks at one slot: Some(quiet frame) when it is quiet enough.
    let mut look = |sl: usize, slots: &[Slot]| -> Result<Option<Quiet>, ()> {
        let f = sl + grid.lead;
        if f >= frames {
            return Err(());
        }
        let slot = slots[sl];
        let peak = slot.peak.max(slot.head_peak);
        if peak <= threshold {
            return Ok(Some(Quiet { frame: f, peak, quiet: true }));
        }
        let rms = ((slot.sq + slot.head_sq) / ((s + ov) as f64 * ch as f64)).sqrt();
        if best.is_none_or(|b| rms < b.0) {
            best = Some((rms, f, peak));
        }
        Ok(None)
    };

    let fs = ch * 4;
    let mut buf = vec![0u8; 1 << 16];
    let mut filled = 0usize;
    let mut found = None;
    let mut exhausted = false;
    'read: loop {
        if progress.cancel.load(Ordering::Relaxed) {
            p.kill();
            return Err("cancelled".into());
        }
        let n = out.read(&mut buf[filled..]).map_err(|e| format!("ffmpeg (decoding): {e}"))?;
        if n == 0 {
            break;
        }
        filled += n;
        let whole = filled / fs * fs;
        for frame in buf[..whole].chunks_exact(fs) {
            if pos >= ps {
                let (mut peak, mut sq) = (0f32, 0f64);
                for c in frame.as_chunks::<4>().0 {
                    let v = f32::from_le_bytes(*c);
                    peak = peak.max(v.abs());
                    sq += (v as f64) * (v as f64);
                }
                let rel = pos - ps;
                let (sl, k) = (rel / s, rel % s);
                if slots.len() <= sl {
                    slots.resize(sl + 1, Slot::default());
                }
                slots[sl].peak = slots[sl].peak.max(peak);
                slots[sl].sq += sq;
                if k < ov && sl > 0 {
                    slots[sl - 1].head_peak = slots[sl - 1].head_peak.max(peak);
                    slots[sl - 1].head_sq += sq;
                }
            }
            pos += 1;
        }
        buf.copy_within(whole..filled, 0);
        filled -= whole;
        // A slot is judged when the start of the next one is there.
        while pos >= ps + (evaluated + 1) * s + ov && evaluated < slots.len() {
            match look(evaluated, &slots) {
                Ok(Some(q)) => {
                    found = Some(q);
                    break 'read;
                }
                Ok(None) => evaluated += 1,
                Err(()) => {
                    exhausted = true;
                    break 'read;
                }
            }
        }
    }
    if found.is_none() && !exhausted && evaluated == 0 {
        // A track of only a few frames: judged with what there is (else the frames at the very end, whose support
        // is not all there, are not candidates).
        while evaluated < slots.len() {
            match look(evaluated, &slots) {
                Ok(Some(q)) => {
                    found = Some(q);
                    break;
                }
                Ok(None) => evaluated += 1,
                Err(()) => break,
            }
        }
    }
    if found.is_some() || exhausted {
        p.kill();
    } else {
        p.finish()?;
    }
    if let Some(q) = found {
        return Ok(q);
    }
    best.map(|(_, frame, peak)| Quiet { frame, peak, quiet: false }).ok_or_else(|| "The second track has no frame to start the export with".to_owned())
}

// ------------------------------------------------------------------------------------------------ encoder settings

/// ffmpeg's mix level options for the 3-bit codes of the extended bit stream information (A/52 Annex D).
const EXT_MIXLEV: [&str; 8] = ["1.4142135623730951", "1.189207115002721", "1.0", "0.8408964152537145", "0.7071067811865476", "0.5946035575013605", "0.5", "0.0"];
const CMIXLEV: [&str; 3] = ["0.7071067811865476", "0.5946035575013605", "0.5"];
const SURMIXLEV: [&str; 3] = ["0.7071067811865476", "0.5", "0.0"];

/// The ffmpeg encoder options that give an AC-3 or E-AC-3 frame the header fields of `h`.
fn dolby_options(h: &DolbyHeader) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut opt = |name: &str, value: String| {
        a.push(format!("-{name}"));
        a.push(value);
    };
    opt("dialnorm", format!("-{}", if h.dialnorm == 0 { 31 } else { h.dialnorm }));
    if let Some(m) = h.bsmod {
        opt("audio_service_type", m.to_string());
    }
    if !h.eac3 {
        if let Some(c) = h.cmixlev.and_then(|c| CMIXLEV.get(c as usize)) {
            opt("center_mixlev", (*c).to_owned());
        }
        if let Some(c) = h.surmixlev.and_then(|c| SURMIXLEV.get(c as usize)) {
            opt("surround_mixlev", (*c).to_owned());
        }
    }
    if let Some(v) = h.dsurmod {
        opt("dsur_mode", v.to_string());
    }
    if let Some(v) = h.mixlevel {
        opt("mixing_level", (80 + v as u32).to_string());
    }
    if let Some(v) = h.roomtyp.filter(|v| *v < 3) {
        opt("room_type", v.to_string());
    }
    if let Some(v) = h.copyrightb {
        opt("copyright", (v as u8).to_string());
    }
    if let Some(v) = h.origbs {
        opt("original", (v as u8).to_string());
    }
    if let Some(v) = h.dmixmod {
        opt("dmix_mode", v.to_string());
    }
    for (name, code) in [("ltrt_cmixlev", h.ltrtcmixlev), ("ltrt_surmixlev", h.ltrtsurmixlev), ("loro_cmixlev", h.lorocmixlev), ("loro_surmixlev", h.lorosurmixlev)] {
        if let Some(v) = code {
            opt(name, EXT_MIXLEV[v as usize & 7].to_owned());
        }
    }
    if let Some(v) = h.dsurexmod {
        opt("dsurex_mode", v.to_string());
    }
    if let Some(v) = h.dheadphonmod {
        opt("dheadphone_mode", v.to_string());
    }
    if let Some(v) = h.adconvtyp {
        opt("ad_conv_type", v.to_string());
    }
    a
}

/// The header of the source frame the encoder's frames are modelled on.
#[derive(Clone, Debug)]
enum Model {
    Dolby(DolbyHeader),
    Adts(AdtsHeader),
}

/// What an encoder process is started with.
struct EncoderSpec {
    codec: FrameCodec,
    rate: u32,
    channels: usize,
    layout: String,
    /// Bits per second.
    bitrate: u64,
    model: Model,
}

impl EncoderSpec {
    /// Everything after `ffmpeg`: raw f32 on stdin, the raw stream on stdout.
    fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-v", "error", "-f", "f32le", "-ar"].map(String::from).into();
        a.push(self.rate.to_string());
        if self.layout.is_empty() {
            a.extend(["-ac".to_owned(), self.channels.to_string()]);
        } else {
            a.extend(["-ch_layout".to_owned(), self.layout.clone()]);
        }
        a.extend(["-i", "-"].map(String::from));
        match self.codec {
            FrameCodec::Ac3 => a.extend(["-c:a", "ac3"].map(String::from)),
            FrameCodec::Eac3 => a.extend(["-c:a", "eac3"].map(String::from)),
            FrameCodec::Aac => a.extend(["-c:a", "aac", "-profile:a", "aac_low"].map(String::from)),
        }
        a.extend(["-b:a".to_owned(), self.bitrate.to_string()]);
        if let Model::Dolby(h) = &self.model {
            a.extend(dolby_options(h));
        }
        a.extend(["-f".to_owned(), self.codec.muxer().to_owned(), "-".to_owned()]);
        a
    }
}

/// The settings that make the encoder's frames like the source's: the bit rate of the model frame (AC-3: its
/// frame size code; E-AC-3: the bit rate that gives its frame size; AAC: the average of the whole stream).
fn encoder_spec(job: &Job, grid: &FrameGrid, data: &[u8], frames: &[(usize, usize)], model_frame: usize) -> Result<EncoderSpec, String> {
    let (at, len) = frames[model_frame];
    let bytes = &data[at..at + len];
    let (bitrate, model) = match grid.codec {
        FrameCodec::Ac3 | FrameCodec::Eac3 => {
            let h = parse_dolby(bytes).ok_or("Cannot read a frame header of the second track")?;
            let bitrate = match h.bitrate_kbps {
                Some(kbps) if !h.eac3 => kbps as u64 * 1000,
                _ => h.frame_len as u64 * 8 * h.sample_rate as u64 / h.samples as u64,
            };
            (bitrate, Model::Dolby(h))
        }
        FrameCodec::Aac => {
            let h = parse_adts(bytes).ok_or("Cannot read a frame header of the second track")?;
            let total: usize = frames.iter().map(|f| f.1).sum();
            let seconds = frames.len() as f64 * grid.duration();
            ((total as f64 * 8.0 / seconds).round() as u64, Model::Adts(h))
        }
    };
    Ok(EncoderSpec { codec: grid.codec, rate: grid.rate, channels: job.stream.channels as usize, layout: job.stream.layout.clone(), bitrate, model })
}

// ------------------------------------------------------------------------------------------------ the sink

/// The audio of one run of encoded frames: from sample `start` (may be negative: zeros before the timeline) to
/// `end` of the timeline, in samples.
struct Window {
    start: i64,
    end: i64,
    args: Vec<String>,
}

struct Live {
    proc: Proc,
    stdin: Option<ChildStdin>,
    reader: JoinHandle<Vec<u8>>,
}

enum State {
    Pending,
    Live(Live),
    Done(Vec<u8>),
}

/// Receives the rendered timeline (interleaved f32 as bytes) and passes the audio of every window on to its own
/// ffmpeg encoder, which is started when the window begins and finished when it ends.
struct SpanSink {
    ffmpeg: PathBuf,
    channels: usize,
    windows: Vec<Window>,
    states: Vec<State>,
    /// Timeline samples received so far.
    n: i64,
    zeros: Vec<u8>,
    /// The highest sample magnitude in the first `first_len` samples.
    first_peak: f32,
    first_len: i64,
}

impl SpanSink {
    fn new(ffmpeg: PathBuf, channels: usize, windows: Vec<Window>, first_len: i64) -> Self {
        let states = windows.iter().map(|_| State::Pending).collect();
        Self { ffmpeg, channels, windows, states, n: 0, zeros: vec![0; 4096 * channels * 4], first_peak: 0.0, first_len }
    }

    fn start_window(&mut self, i: usize) -> std::io::Result<()> {
        let mut cmd = ffmpeg::command(&self.ffmpeg);
        cmd.args(&self.windows[i].args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| std::io::Error::other(format!("cannot run ffmpeg (encoding): {e}")))?;
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().unwrap();
        let proc = Proc::new("ffmpeg (encoding)", child);
        let reader = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = stdout.read_to_end(&mut v);
            v
        });
        self.states[i] = State::Live(Live { proc, stdin, reader });
        Ok(())
    }

    /// Writes to the encoder of window `i`; if that fails, the encoder's own message is the error.
    fn send(&mut self, i: usize, bytes: &[u8]) -> std::io::Result<()> {
        let State::Live(live) = &mut self.states[i] else { return Ok(()) };
        let Err(e) = live.stdin.as_mut().map_or(Ok(()), |s| s.write_all(bytes)) else { return Ok(()) };
        let State::Live(mut live) = std::mem::replace(&mut self.states[i], State::Done(Vec::new())) else { unreachable!() };
        drop(live.stdin.take());
        Err(match live.proc.finish_text() {
            Err(msg) => std::io::Error::other(msg),
            Ok(_) => e,
        })
    }

    fn send_zeros(&mut self, i: usize, mut count: i64) -> std::io::Result<()> {
        let fs = self.channels * 4;
        while count > 0 {
            let k = count.min(4096) as usize;
            let zeros = std::mem::take(&mut self.zeros);
            let r = self.send(i, &zeros[..k * fs]);
            self.zeros = zeros;
            r?;
            count -= k as i64;
        }
        Ok(())
    }

    fn close(&mut self, i: usize) -> std::io::Result<()> {
        let State::Live(mut live) = std::mem::replace(&mut self.states[i], State::Done(Vec::new())) else { return Ok(()) };
        drop(live.stdin.take());
        live.proc.finish_text().map_err(std::io::Error::other)?;
        let data = live.reader.join().map_err(|_| std::io::Error::other("ffmpeg (encoding): reading its output failed"))?;
        self.states[i] = State::Done(data);
        Ok(())
    }

    /// Takes in the samples at `n..` (whole frames).
    fn feed(&mut self, data: &[u8]) -> std::io::Result<()> {
        let fs = self.channels * 4;
        let k = (data.len() / fs) as i64;
        let (a, b) = (self.n, self.n + k);
        for i in 0..self.windows.len() {
            if matches!(self.states[i], State::Done(_)) {
                continue;
            }
            let (s, e) = (self.windows[i].start, self.windows[i].end);
            if matches!(self.states[i], State::Pending) {
                if s >= b {
                    break;
                }
                self.start_window(i)?;
                if s < 0 {
                    self.send_zeros(i, -s)?;
                }
            }
            let (lo, hi) = (s.max(a), e.min(b));
            if hi > lo {
                self.send(i, &data[(lo - a) as usize * fs..(hi - a) as usize * fs])?;
            }
            if e <= b {
                self.close(i)?;
            }
        }
        self.n = b;
        Ok(())
    }

    /// The timeline ended: the rest of the windows gets silence. Returns the encoded streams, one per window.
    fn finish(mut self) -> std::io::Result<Vec<Vec<u8>>> {
        let end = self.windows.iter().map(|w| w.end).max().unwrap_or(0);
        let fs = self.channels * 4;
        let zeros = std::mem::take(&mut self.zeros);
        while self.n < end {
            let k = (end - self.n).min(4096) as usize;
            self.feed(&zeros[..k * fs])?;
        }
        let mut out = Vec::new();
        for st in std::mem::take(&mut self.states) {
            match st {
                State::Done(d) => out.push(d),
                _ => return Err(std::io::Error::other("an encoder did not finish")),
            }
        }
        Ok(out)
    }
}

impl Write for SpanSink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let fs = self.channels * 4;
        if !data.len().is_multiple_of(fs) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "partial sample frame"));
        }
        if self.n < self.first_len {
            let upto = ((self.first_len - self.n) as usize * fs).min(data.len());
            for c in data[..upto].as_chunks::<4>().0 {
                self.first_peak = self.first_peak.max(f32::from_le_bytes(*c).abs());
            }
        }
        self.feed(data)?;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for SpanSink {
    fn drop(&mut self) {
        for st in self.states.drain(..) {
            if let State::Live(mut live) = st {
                drop(live.stdin.take());
                live.proc.kill();
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------ headers

/// Field by field differences of two Dolby headers (the dynamic range words and what only describes the position
/// in the stream are left out): `(field, source, encoded)`.
fn dolby_diffs(src: &DolbyHeader, enc: &DolbyHeader) -> Vec<(&'static str, String, String)> {
    let mut out = Vec::new();
    macro_rules! cmp {
        ($($f:ident),* $(,)?) => {$(
            if src.$f != enc.$f {
                out.push((stringify!($f), format!("{:?}", src.$f), format!("{:?}", enc.$f)));
            }
        )*};
    }
    cmp!(
        eac3, bsid, fscod, fscod2, sample_rate, samples, strmtyp, substreamid, numblkscod, chanmap, bsmod, acmod, lfeon, cmixlev, surmixlev, dsurmod, dialnorm,
        langcod, audprodie, mixlevel, roomtyp, dialnorm2, langcod2, mixlevel2, roomtyp2, copyrightb, origbs, timecod1, timecod2, dmixmod, ltrtcmixlev,
        ltrtsurmixlev, lorocmixlev, lorosurmixlev, dsurexmod, dheadphonmod, adconvtyp, xbsi2, encinfo, mixmdate, infomdate, lfemixlevcod, pgmscl, pgmscl2,
        extpgmscl, mixdef, panmean, paninfo, panmean2, paninfo2, adconvtyp2, sourcefscod, convsync, frmsizecod_conv, addbsi,
    );
    if src.eac3 {
        cmp!(frmsiz);
    } else {
        // At 44.1 kHz the frame size alternates by a word (the lowest bit of the size code).
        let (a, b) = (src.frmsizecod, enc.frmsizecod);
        if (a, b) != (None, None) && (a.map(|v| v >> 1) != b.map(|v| v >> 1) || (src.fscod != 1 && a != b)) {
            out.push(("frmsizecod", format!("{a:?}"), format!("{b:?}")));
        }
    }
    out
}

fn adts_diffs(src: &AdtsHeader, enc: &AdtsHeader) -> Vec<(&'static str, String, String)> {
    let mut out = Vec::new();
    macro_rules! cmp {
        ($($f:ident),* $(,)?) => {$(
            if src.$f != enc.$f {
                out.push((stringify!($f), format!("{:?}", src.$f), format!("{:?}", enc.$f)));
            }
        )*};
    }
    cmp!(mpeg2, protection_absent, profile, sampling_frequency_index, channel_configuration, raw_data_blocks);
    out
}

/// The frame sizes of an AC-3 or E-AC-3 stream stay the source's (else its bit rate would change).
fn check_size(src: &DolbyHeader, enc: &DolbyHeader) -> Result<(), String> {
    let same = enc.frame_len == src.frame_len || (!src.eac3 && src.fscod == 1 && enc.bitrate_kbps == src.bitrate_kbps);
    if same { Ok(()) } else { Err(format!("an encoded frame has {} bytes, the source's have {}: the bit rate of the stream would change", enc.frame_len, src.frame_len)) }
}

// ------------------------------------------------------------------------------------------------ the export

/// Exports `job` (whose second track has the frame grid `grid`) as a raw stream at `job.output`.
pub fn run(tools: &Tools, job: &Job, grid: &FrameGrid, progress: &Progress, stage: &AtomicU32) -> Result<Report, String> {
    let rate = job.stream.sample_rate;
    let channels = job.stream.channels as usize;
    if grid.rate != rate || channels == 0 {
        return Err("the frame grid does not belong to the second track".into());
    }
    if !export::sox_effects(job.mode, job.factor, job.edit.pitch_cents).is_empty() {
        return Err("a frame-based export keeps the audio as it is: no stretching or pitch".into());
    }
    let len = job.duration.or(job.stream.duration).ok_or("the length of the second track is unknown")?;
    let edit = &job.edit;
    // As the normal export knows the length: the end of the last segment, at its offset.
    let end = edit.tail.map_or(len, |t| t.min(len)) - edit.offsets.last().copied().unwrap_or(0.0);
    let (s, d) = (grid.samples as i64, grid.duration());

    stage.store(STAGE_READING, Ordering::Relaxed);
    let tmp = Scratch { path: with_suffix(&job.output, ".hdsync-frames.tmp") };
    let part = Scratch { path: with_suffix(&job.output, ".part") };
    extract(tools, job, grid.codec, &tmp.path, progress)?;
    let file = std::fs::File::open(&tmp.path).map_err(|e| format!("cannot read {}: {e}", tmp.path.display()))?;
    // SAFETY: the file is our own scratch file, which nothing else writes while it is mapped.
    let map = unsafe { memmap2::Mmap::map(&file) }.map_err(|e| format!("cannot read {}: {e}", tmp.path.display()))?;
    let frames = split_frames(grid.codec, &map);
    if frames.len() <= grid.lead {
        return Err("Cannot read the frames of the second track".into());
    }

    let mut actions = plan(edit, grid, frames.len(), end);
    let total = actions.len();
    if total == 0 {
        return Err("there is nothing to export".into());
    }

    // The first frame: silence is not encoded but taken from the file, so its header is the stream's first.
    let mut first = FirstFrame::AsPlanned;
    let ov = grid.codec.overlap_samples() as f64 / rate as f64;
    if actions[0] == FrameAction::Encode && audible_from(edit) >= d + ov - 0.25 / rate as f64 {
        stage.store(STAGE_QUIET, Ordering::Relaxed);
        let q = find_quiet_frame(tools, job, grid, frames.len(), progress)?;
        actions[0] = FrameAction::Copy(q.frame);
        first = FirstFrame::Replaced { frame: q.frame, peak_db: to_db(q.peak), quiet: q.quiet };
    }
    let spans = plan_spans(&actions);

    // The encoded runs.
    let mut kept: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut outputs: Vec<Vec<u8>> = Vec::new();
    let mut diffs: BTreeMap<String, usize> = BTreeMap::new();
    if !spans.is_empty() {
        stage.store(STAGE_ENCODING, Ordering::Relaxed);
        let delay = encoder_delay(grid.codec);
        let mut windows = Vec::new();
        let mut specs = Vec::new();
        for &(s0, s1) in &spans {
            // The frame before the run (a copy), else the one after it, else the first frame of the file.
            let model = match (s0.checked_sub(1).map(|i| actions[i]), actions.get(s1).copied()) {
                (Some(FrameAction::Copy(f)), _) | (_, Some(FrameAction::Copy(f))) => f,
                _ => grid.lead,
            };
            let spec = encoder_spec(job, grid, &map, &frames, model)?;
            windows.push(Window { start: (s0 as i64 - PRE_ROLL as i64) * s + delay, end: (s1 as i64 + PRE_ROLL as i64) * s + delay, args: spec.args() });
            specs.push(spec);
        }
        let mut sink = SpanSink::new(tools.ffmpeg.clone(), channels, windows, s + grid.codec.overlap_samples() as i64);
        match export::pipeline(tools, None, &[], job, channels, progress, &mut sink) {
            Ok((_, None)) => {}
            Ok((_, Some(e))) => return Err(e),
            Err(PipeError::Cancelled) => return Err("cancelled".into()),
            Err(PipeError::Failed(e)) => return Err(e),
            Err(PipeError::Render(e)) => return Err(e.to_string()),
        }
        if matches!(first, FirstFrame::Replaced { .. }) && sink.first_peak > 1e-6 {
            return Err(format!("the start of the export is not silent (peak {:.1} dBFS), so its first frame cannot come from the file", to_db(sink.first_peak)));
        }
        outputs = sink.finish().map_err(|e| e.to_string())?;
        for (i, &(s0, s1)) in spans.iter().enumerate() {
            let out = &outputs[i];
            let encoded = split_frames(grid.codec, out);
            let want = PRE_ROLL + (s1 - s0);
            if encoded.len() < want || encoded.len() > want + 4 {
                return Err(format!("the encoder made {} frames for the frames {s0} to {}, expected {want} or a few more", encoded.len(), s1 - 1));
            }
            let run = encoded[PRE_ROLL..want].to_vec();
            match &specs[i].model {
                Model::Dolby(src) => {
                    for &(at, l) in &run {
                        let enc = parse_dolby(&out[at..at + l]).ok_or("the encoder wrote a frame without a readable header")?;
                        check_size(src, &enc)?;
                        for (field, a, b) in dolby_diffs(src, &enc) {
                            *diffs.entry(format!("{field}: {a} -> {b}")).or_default() += 1;
                        }
                    }
                }
                Model::Adts(src) => {
                    for &(at, l) in &run {
                        let enc = parse_adts(&out[at..at + l]).ok_or("the encoder wrote a frame without a readable header")?;
                        for (field, a, b) in adts_diffs(src, &enc) {
                            *diffs.entry(format!("{field}: {a} -> {b}")).or_default() += 1;
                        }
                    }
                }
            }
            kept.push(run);
        }
    }

    // The stream.
    stage.store(STAGE_WRITING, Ordering::Relaxed);
    let mut w = std::io::BufWriter::new(std::fs::File::create(&part.path).map_err(|e| format!("cannot write {}: {e}", part.path.display()))?);
    let mut next = vec![0usize; spans.len()];
    let mut span = 0usize;
    let (mut copied, mut encoded) = (0usize, 0usize);
    for (m, action) in actions.iter().enumerate() {
        let bytes: &[u8] = match action {
            FrameAction::Copy(i) => {
                copied += 1;
                let (at, l) = frames[*i];
                &map[at..at + l]
            }
            FrameAction::Encode => {
                encoded += 1;
                while spans[span].1 <= m {
                    span += 1;
                }
                let (at, l) = kept[span][next[span]];
                next[span] += 1;
                &outputs[span][at..at + l]
            }
        };
        w.write_all(bytes).map_err(|e| format!("cannot write {}: {e}", part.path.display()))?;
    }
    w.flush().map_err(|e| format!("cannot write {}: {e}", part.path.display()))?;
    drop(w);
    std::fs::rename(&part.path, &job.output).map_err(|e| format!("cannot write {}: {e}", job.output.display()))?;

    let mut diffs: Vec<String> = diffs.into_iter().map(|(k, n)| format!("{k} ({n} frames)")).collect();
    diffs.sort();
    Ok(Report { codec: grid.codec, seconds: total as f64 * d, total, copied, encoded, first, diffs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ExportFormat, StretchMode};
    use crate::cut::{GapFill, GapMode};
    use crate::export::Settings;
    use std::process::Command;

    fn tools() -> Tools {
        Tools { ffmpeg: "ffmpeg".into(), ffprobe: "ffprobe".into(), sox: None }
    }

    fn ffmpeg_run(args: &[&str]) {
        let out = Command::new("ffmpeg").args(["-v", "error", "-y", "-nostdin"]).args(args).output().expect("ffmpeg");
        assert!(out.status.success(), "ffmpeg {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// Interleaved samples as the app decodes `file` (all channels, native layout, no DRC).
    fn decode(file: &Path) -> Vec<f32> {
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-drc_scale", "0", "-i"])
            .arg(file)
            .args(["-map", "0:a:0", "-f", "f32le", "pipe:1"])
            .output()
            .expect("ffmpeg");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
    }

    /// `seconds` of noise (one noise per channel, the first second silent when `silent_first`) as input arguments.
    fn noise_input(layout: &str, channels: usize, seconds: u32, silent_first: bool) -> Vec<String> {
        let mut a = Vec::new();
        for i in 0..channels {
            a.extend(["-f".to_owned(), "lavfi".into(), "-i".into(), format!("anoisesrc=d={seconds}:c=pink:r=48000:a=0.25:seed={}", i + 1)]);
        }
        let gate = if silent_first { ",volume='if(gte(t,1),1,0)':eval=frame" } else { "" };
        if channels == 1 {
            a.extend(["-af".to_owned(), gate.trim_start_matches(',').to_owned()]);
            if !silent_first {
                a.truncate(a.len() - 2);
            }
        } else {
            let ins: String = (0..channels).map(|i| format!("[{i}:a]")).collect();
            a.extend(["-filter_complex".to_owned(), format!("{ins}join=inputs={channels}:channel_layout={layout}{gate}")]);
        }
        a
    }

    /// `seconds` of a different mixture of tones and a little noise on each channel (the first second silent when
    /// `silent_first`) as input arguments. Tones, unlike noise, leave little for the decoders' dither to fill in, so
    /// two decodes of the same frames match closely.
    fn tone_input(layout: &str, channels: usize, seconds: u32, silent_first: bool) -> Vec<String> {
        let exprs: Vec<String> = (0..channels)
            .map(|i| {
                let f = 300.0 + 170.0 * i as f64;
                let gate = if silent_first { "gte(t,1)*" } else { "" };
                format!("{gate}(0.3*sin(2*PI*{f}*t)+0.1*sin(2*PI*{}*t*(1+0.1*sin(2*PI*0.3*t)))+(random({i})-0.5)*0.01)", f * 2.7)
            })
            .collect();
        vec!["-f".to_owned(), "lavfi".into(), "-i".into(), format!("aevalsrc=exprs='{}':c={layout}:s=48000:d={seconds}", exprs.join("|"))]
    }

    /// The shift in samples (0..max) at which `decoded` best matches `input` (channel 0 of `channels`), by correlation.
    fn find_delay(input: &[f32], decoded: &[f32], channels: usize, max: usize) -> (usize, f64) {
        let ch0 = |v: &[f32]| -> Vec<f32> { v.iter().step_by(channels).copied().collect() };
        let (a, b) = (ch0(input), ch0(decoded));
        let (from, len) = (30_000usize, 30_000usize);
        let mut best = (0usize, f64::MIN);
        for s in 0..max {
            let (mut dot, mut ea, mut eb) = (0f64, 0f64, 0f64);
            for i in from..from + len {
                let (x, y) = (a[i] as f64, b[i + s] as f64);
                dot += x * y;
                ea += x * x;
                eb += y * y;
            }
            let c = dot / (ea * eb).sqrt().max(1e-12);
            if c > best.1 {
                best = (s, c);
            }
        }
        best
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    #[allow(clippy::type_complexity)]
    fn the_encoder_delays_are_what_the_constants_say() {
        let dir = std::env::temp_dir().join("hdsync-frame-export-delay");
        std::fs::create_dir_all(&dir).unwrap();
        let cases: &[(&str, FrameCodec, &str, usize, &[&str], i64)] = &[
            ("a1.ac3", FrameCodec::Ac3, "mono", 1, &["-c:a", "ac3", "-b:a", "192k"], AC3_DELAY),
            ("a2.ac3", FrameCodec::Ac3, "stereo", 2, &["-c:a", "ac3", "-b:a", "448k"], AC3_DELAY),
            ("a6.ac3", FrameCodec::Ac3, "5.1", 6, &["-c:a", "ac3", "-b:a", "640k"], AC3_DELAY),
            ("e1.eac3", FrameCodec::Eac3, "mono", 1, &["-c:a", "eac3", "-b:a", "192k"], EAC3_DELAY),
            ("e2.eac3", FrameCodec::Eac3, "stereo", 2, &["-c:a", "eac3", "-b:a", "448k"], EAC3_DELAY),
            ("e6.eac3", FrameCodec::Eac3, "5.1", 6, &["-c:a", "eac3", "-b:a", "1024k"], EAC3_DELAY),
            ("c1.aac", FrameCodec::Aac, "mono", 1, &["-c:a", "aac", "-b:a", "192k"], AAC_DELAY),
            ("c2.aac", FrameCodec::Aac, "stereo", 2, &["-c:a", "aac", "-b:a", "256k"], AAC_DELAY),
            ("c6.aac", FrameCodec::Aac, "5.1", 6, &["-c:a", "aac", "-b:a", "512k"], AAC_DELAY),
        ];
        for &(name, codec, layout, channels, enc, want) in cases {
            let raw = dir.join(format!("{name}.f32"));
            let mut a = noise_input(layout, channels, 3, false);
            a.extend(["-f".to_owned(), "f32le".into(), raw.to_str().unwrap().to_owned()]);
            ffmpeg_run(&a.iter().map(String::as_str).collect::<Vec<_>>());
            let es = dir.join(name);
            let mut a = vec!["-f", "f32le", "-ar", "48000", "-ch_layout", layout, "-i", raw.to_str().unwrap()];
            a.extend_from_slice(enc);
            a.extend(["-f", codec.muxer(), es.to_str().unwrap()]);
            ffmpeg_run(&a);
            let input: Vec<f32> = std::fs::read(&raw).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            let (shift, corr) = find_delay(&input, &decode(&es), channels, 3000);
            println!("{name}: delay {shift} samples (correlation {corr:.4})");
            assert_eq!(shift as i64, want, "{name}: the measured delay is {shift}");
            assert!(corr > 0.9, "{name}: correlation {corr}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------------------------------------------------------------------------------ end to end

    fn export_job(input: &Path, stream: &ffmpeg::AudioStream, edit: &Edit, output: PathBuf, frames: Option<FrameGrid>) -> Job {
        Job {
            input: input.to_path_buf(),
            stream: stream.clone(),
            mode: StretchMode::Untouched,
            factor: 1.0,
            edit: edit.clone(),
            output,
            duration: stream.duration,
            original: None,
            fill_downmix: None,
            original_mix: None,
            settings: Settings { format: ExportFormat::Wav, wav_bits: 32, ..Settings::default() },
            frames,
            frame_based: frames.is_some(),
        }
    }

    fn run_export(job: Job) -> export::Finished {
        let running = export::start(&tools(), job, eframe::egui::Context::default()).unwrap();
        let t = std::time::Instant::now();
        loop {
            if let Ok(r) = running.rx.try_recv() {
                return r.unwrap_or_else(|e| panic!("export failed: {e}"));
            }
            assert!(t.elapsed() < std::time::Duration::from_secs(300), "export timeout");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// SNR in dB of `got` against `want` over the slots `slots` (frame numbers; `base(m)` is the first sample of the
    /// slot in `got`, `base_want(m)` in `want`), plus the largest error.
    fn snr(got: &[f32], want: &[f32], channels: usize, slots: &[(usize, usize)], slot: usize) -> (f64, f64) {
        let (mut sig, mut err, mut max) = (0f64, 0f64, 0f64);
        for &(g, w) in slots {
            for i in 0..slot * channels {
                let (x, y) = (got.get(g * channels + i).copied().unwrap_or(0.0) as f64, want.get(w * channels + i).copied().unwrap_or(0.0) as f64);
                sig += y * y;
                err += (x - y) * (x - y);
                max = max.max((x - y).abs());
            }
        }
        (10.0 * (sig / err.max(1e-30)).log10(), max)
    }

    struct Case {
        name: &'static str,
        file: &'static str,
        layout: &'static str,
        channels: usize,
        enc: &'static [&'static str],
        /// Minimum SNR of the encoded frames against the normal export, dB.
        min_snr: f64,
    }

    fn end_to_end(case: Case) {
        let dir = std::env::temp_dir().join(format!("hdsync-frame-export-{}", case.name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tools = tools();
        let input = dir.join(case.file);
        let mut a = tone_input(case.layout, case.channels, 22, true);
        a.extend(case.enc.iter().map(|s| s.to_string()));
        a.push(input.to_str().unwrap().to_owned());
        ffmpeg_run(&a.iter().map(String::as_str).collect::<Vec<_>>());
        let stream = ffmpeg::probe(&tools, &input).unwrap().remove(0);
        let grid = crate::frames::probe_grid(&tools, &input, &stream).unwrap();
        let (s, d, ch) = (grid.samples as usize, grid.duration(), case.channels);
        let ps = (grid.phase * grid.rate as f64).round() as usize;

        // A delay of four frames, a gap of ten frames, an overlap of eight frames and a removed segment.
        let o0 = grid.snap_offset(-4.0 * d);
        let (o1, o2) = (o0 - 10.0 * d, o0 - 10.0 * d + 8.0 * d);
        let cuts: Vec<f64> = [4.0, 8.0, 12.0, 15.0].iter().map(|c| grid.snap_u(*c)).collect();
        let mut edit = Edit {
            cuts: cuts.clone(),
            resume: cuts.clone(),
            head: None,
            tail: None,
            offsets: vec![o0, o1, o2, o2, o2],
            gaps: vec![GapFill { mode: GapMode::Silence, fade: 0.01, ..GapFill::default() }; 4],
            original_fx: Default::default(),
            pitch_cents: 0.0,
        };
        edit.delete_segment(3, true, f64::INFINITY).unwrap();
        assert_eq!(edit.joins().iter().map(|j| j.kind).collect::<Vec<_>>(), vec![crate::cut::JoinKind::Gap, crate::cut::JoinKind::Overlap, crate::cut::JoinKind::Joined]);

        // The normal export (WAV) and the frame export.
        let wav = dir.join("normal.wav");
        run_export(export_job(&input, &stream, &edit, wav.clone(), None));
        let out = dir.join(format!("out.{}", grid.codec.extension()));
        let t0 = std::time::Instant::now();
        let finished = run_export(export_job(&input, &stream, &edit, out.clone(), Some(grid)));
        let report = finished.frame.expect("a frame report");
        println!("{}: export took {:?}", case.name, t0.elapsed());
        for l in report.lines() {
            println!("{}: {l}", case.name);
        }
        assert!(!dir.join(format!("out.{}.part", grid.codec.extension())).exists());
        assert!(!dir.join(format!("out.{}.hdsync-frames.tmp", grid.codec.extension())).exists());

        // The frames.
        let src_es = dir.join(format!("srces.{}", grid.codec.extension()));
        ffmpeg_run(&["-i", input.to_str().unwrap(), "-map", "0:a:0", "-c", "copy", "-f", grid.codec.muxer(), src_es.to_str().unwrap()]);
        let src_bytes = std::fs::read(&src_es).unwrap();
        let src_frames = split_frames(grid.codec, &src_bytes);
        let out_bytes = std::fs::read(&out).unwrap();
        let out_frames = split_frames(grid.codec, &out_bytes);
        let len = stream.duration.unwrap();
        let end = len - edit.offsets.last().unwrap();
        let mut actions = plan(&edit, &grid, src_frames.len(), end);
        assert_eq!(out_frames.iter().map(|f| f.1).sum::<usize>(), out_bytes.len(), "every byte belongs to a frame");
        assert_eq!(out_frames.len(), actions.len(), "frame count = plan length");
        assert_eq!((report.copied + report.encoded, report.total), (actions.len(), actions.len()));
        let FirstFrame::Replaced { frame, peak_db, quiet } = report.first.clone() else { panic!("the first frame should come from the file: {report:?}") };
        assert!(quiet && peak_db <= QUIET_DB, "{peak_db}");
        assert_eq!(frame, grid.lead, "the silent first second: the first frame of the file is found");
        assert_eq!(actions[0], FrameAction::Encode);
        actions[0] = FrameAction::Copy(frame);
        let src_frame = |i: usize| &src_bytes[src_frames[i].0..src_frames[i].0 + src_frames[i].1];
        let mut encoded_frames = Vec::new();
        for (m, act) in actions.iter().enumerate() {
            let got = &out_bytes[out_frames[m].0..out_frames[m].0 + out_frames[m].1];
            match act {
                FrameAction::Copy(i) => assert!(got == src_frame(*i), "frame {m} is not a copy of source frame {i}"),
                FrameAction::Encode => encoded_frames.push(m),
            }
        }
        assert_eq!(encoded_frames.len(), report.encoded);
        println!("{}: {} frames, {} copied, {} re-encoded", case.name, actions.len(), report.copied, report.encoded);
        assert!(encoded_frames.len() > 20 && report.copied > 100);

        // Headers of the encoded frames equal the source's except DRC.
        match grid.codec {
            FrameCodec::Aac => {
                let src = parse_adts(src_frame(grid.lead + 5)).unwrap();
                for &m in &encoded_frames {
                    let h = parse_adts(&out_bytes[out_frames[m].0..out_frames[m].0 + out_frames[m].1]).unwrap();
                    assert_eq!(adts_diffs(&src, &h), vec![], "frame {m}");
                }
                println!("{}: ADTS header of the source {src:?}", case.name);
            }
            _ => {
                let src = parse_dolby(src_frame(grid.lead + 5)).unwrap();
                println!("{}: source header {src:?}", case.name);
                for &m in &encoded_frames {
                    let h = parse_dolby(&out_bytes[out_frames[m].0..out_frames[m].0 + out_frames[m].1]).unwrap();
                    assert_eq!(dolby_diffs(&src, &h), vec![], "frame {m}");
                    assert_eq!(h.frame_len, src.frame_len);
                    assert!(!h.compre, "no DRC words");
                }
            }
        }
        assert!(report.diffs.is_empty(), "{:?}", report.diffs);

        // Decoded.
        let (got, wavpcm, srcpcm) = (decode(&out), decode(&wav), decode(&input));
        // Copied frames after a copied frame of the source's previous one: the same samples as the source.
        let mut same = Vec::new();
        for m in 1..actions.len() {
            if let (FrameAction::Copy(i), FrameAction::Copy(p)) = (actions[m], actions[m - 1])
                && i == p + 1
                && i > grid.lead
            {
                same.push((m * s, (i - grid.lead) * s + ps));
            }
        }
        // The last frames of the file are cut short by the decoder.
        same.retain(|&(g, w)| (w + s) * ch <= srcpcm.len() && (g + s) * ch <= got.len());
        let (mut sig, mut err, mut max) = (0f64, 0f64, 0f64);
        for &(g, w) in &same {
            for i in 0..s * ch {
                let (x, y) = (got.get(g * ch + i).copied().unwrap_or(0.0) as f64, srcpcm.get(w * ch + i).copied().unwrap_or(0.0) as f64);
                sig += y * y;
                err += (x - y) * (x - y);
                max = max.max((x - y).abs());
            }
        }
        let copy_snr = 10.0 * (sig / err.max(1e-30)).log10();
        println!("{}: copied frames vs the source's decode: SNR {copy_snr:.1} dB, max error {max:.2e} over {} frames", case.name, same.len());
        assert!(copy_snr > 30.0, "copied frames differ from the source's decode: {copy_snr}");

        // Encoded frames against the normal export of the same edit.
        let enc_slots: Vec<(usize, usize)> = encoded_frames.iter().copied().filter(|m| *m > 0).map(|m| (m * s, m * s)).collect();
        let (enc_snr, enc_max) = snr(&got, &wavpcm, ch, &enc_slots.iter().map(|&(a, b)| (a, b)).collect::<Vec<_>>(), s);
        println!("{}: encoded frames vs the normal export: SNR {enc_snr:.1} dB, max error {enc_max:.3}", case.name);
        assert!(enc_snr > case.min_snr, "encoded frames: SNR {enc_snr}");
        // Everything: also fine.
        let all: Vec<(usize, usize)> = (1..actions.len()).map(|m| (m * s, m * s)).collect();
        let (all_snr, _) = snr(&got, &wavpcm, ch, &all, s);
        println!("{}: all frames vs the normal export: SNR {all_snr:.1} dB", case.name);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // The slots of `snr` are given as sample offsets here (see `end_to_end`), so they are divided by the slot length.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn ac3_export_end_to_end() {
        end_to_end(Case {
            name: "ac3",
            file: "src.mka",
            layout: "5.1",
            channels: 6,
            enc: &[
                "-c:a", "ac3", "-b:a", "448k", "-dialnorm", "-27", "-dsur_mode", "on", "-room_type", "small", "-mixing_level", "105", "-dmix_mode", "loro", "-center_mixlev", "0.5946035575013605",
                "-surround_mixlev", "0.5", "-ltrt_cmixlev", "0.7071067811865476", "-ltrt_surmixlev", "0.5", "-loro_cmixlev", "0.5946035575013605", "-loro_surmixlev", "0.5", "-copyright", "1",
                "-original", "0", "-dsurex_mode", "off", "-dheadphone_mode", "on", "-ad_conv_type", "hdcd",
            ],
            min_snr: 25.0,
        });
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn eac3_export_end_to_end() {
        end_to_end(Case {
            name: "eac3",
            file: "src.eac3",
            layout: "5.1",
            channels: 6,
            enc: &[
                "-c:a", "eac3", "-b:a", "640k", "-dialnorm", "-24", "-dsur_mode", "on", "-room_type", "large", "-mixing_level", "100", "-dmix_mode", "ltrt", "-ltrt_cmixlev", "0.7071067811865476",
                "-ltrt_surmixlev", "0.5", "-loro_cmixlev", "0.5946035575013605", "-loro_surmixlev", "0.5", "-copyright", "1", "-original", "0", "-dsurex_mode", "off", "-dheadphone_mode", "on",
                "-ad_conv_type", "hdcd",
            ],
            min_snr: 25.0,
        });
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn aac_export_end_to_end() {
        end_to_end(Case { name: "aac", file: "src.m4a", layout: "stereo", channels: 2, enc: &["-c:a", "aac", "-b:a", "192k"], min_snr: 12.0 });
    }

    /// A source without a quiet frame: the frame at the start of a delayed export is the quietest one of the file.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn without_a_quiet_frame_the_quietest_one_starts_the_stream() {
        let dir = std::env::temp_dir().join("hdsync-frame-export-quietest");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tools = tools();
        let input = dir.join("loud.ac3");
        let mut a = tone_input("stereo", 2, 8, false);
        a.extend(["-c:a", "ac3", "-b:a", "192k"].map(String::from));
        a.push(input.to_str().unwrap().to_owned());
        ffmpeg_run(&a.iter().map(String::as_str).collect::<Vec<_>>());
        let stream = ffmpeg::probe(&tools, &input).unwrap().remove(0);
        let grid = crate::frames::probe_grid(&tools, &input, &stream).unwrap();
        let edit = Edit::new(grid.snap_offset(-5.0 * grid.duration()));
        let out = dir.join("out.ac3");
        let report = run_export(export_job(&input, &stream, &edit, out.clone(), Some(grid))).frame.unwrap();
        for l in report.lines() {
            println!("{l}");
        }
        let FirstFrame::Replaced { frame, peak_db, quiet } = report.first else { panic!("{report:?}") };
        assert!(!quiet && peak_db > QUIET_DB, "{peak_db}");
        let (src, dst) = (std::fs::read(&input).unwrap(), std::fs::read(&out).unwrap());
        let (sf, df) = (split_frames(grid.codec, &src), split_frames(grid.codec, &dst));
        assert_eq!(&dst[df[0].0..df[0].0 + df[0].1], &src[sf[frame].0..sf[frame].0 + sf[frame].1], "the first frame is frame {frame} of the file");
        assert_eq!(report.encoded, 4, "frames 1 to 4 are silence");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
