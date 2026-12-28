//! The pictures of the video preview: time mapping, ffmpeg raw-frame processes, and a stream of them for playing, which also gives a single still. No egui code here.
//!
//! Time. Timeline 0 of a track is the first decoded audio sample, whose stream time is the audio stream's
//! `start_time` (`A`). A picture with stream time `P` therefore belongs to source time `P - A`. The pictures are
//! taken on a grid of the frame rate `F`: picture `j` has stream time `vs + j / F` (`vs` is the video stream's
//! `start_time`), and the one shown at source time `s` is the latest one at or before it,
//! `j = floor((s + A - vs) * F)`.
//!
//! ffmpeg's `-ss c` seeks to container time `c` (the container's `start_time` `cs` is added) and counts the
//! time of the frames it delivers from there: a frame of stream time `P` has time `P - cs - c`. With `c` on the
//! grid, `c = vs - cs + n / F`, the `fps` filter's output slot `k` is exactly picture `n + k`. The first slots may
//! repeat a wrong picture (the one before `c` is dropped), so the first [`SKIP`] slots are not used.

use crate::ffmpeg::{self, VideoInfo};
use crate::i18n::{tr, trf};
use crate::render;
use crate::cut::{Edit, Place};
use crate::config::{StretchMode, VideoDecoding};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Height of the pictures (never more than the source's).
pub const OUT_LINES: u32 = 480;
/// Software decoding of sources taller than this runs without the loop filter (faster, a little less exact).
pub const TALL: u32 = 1088;
/// Slots of a run that are not used (see the module comment).
pub const SKIP: i64 = 2;
/// A graphics card candidate that has delivered no picture by then is given up.
pub const HW_TIMEOUT: Duration = Duration::from_secs(6);
/// Software decoding gets longer to deliver the first picture.
pub const SW_TIMEOUT: Duration = Duration::from_secs(40);
/// Pictures buffered between the playing process and the window.
pub const STREAM_BUFFER: usize = 24;
/// A fraction of a picture that counts as "on the grid" (the container's millisecond timestamps are not exact).
const GRID_EPS: f64 = 0.01;

// ------------------------------------------------------------------------------------------------ time

pub fn fps_f64(info: &VideoInfo) -> f64 {
    info.fps.0 as f64 / info.fps.1 as f64
}

/// The picture shown at source time `s`: the latest one at or before it. `None` before the first picture.
pub fn frame_index(info: &VideoInfo, s: f64) -> Option<i64> {
    let j = ((s + info.audio_start - info.start) * fps_f64(info) + GRID_EPS).floor();
    (j.is_finite() && j >= 0.0).then_some(j as i64)
}

/// Source time at which picture `j` appears.
#[cfg(any(test, debug_assertions))]
pub fn frame_source_time(info: &VideoInfo, j: i64) -> f64 {
    info.start + j as f64 / fps_f64(info) - info.audio_start
}

/// Source time of the picture of timeline time `t`. `slot` is the track the video belongs to (0: the original,
/// 1: the second track, read through the edit and the speed change like its audio). `None`: black (before 0,
/// in a gap, outside the head and tail).
pub fn timeline_to_source(slot: usize, t: f64, edit: &Edit, mode: StretchMode, ratio: f64) -> Option<f64> {
    if !t.is_finite() || t < 0.0 {
        return None;
    }
    if slot == 0 {
        return Some(t);
    }
    if edit.outside(t) {
        return None;
    }
    let offset = match edit.locate(t) {
        Place::Inside(k) => edit.offsets[k],
        Place::Gap { .. } => return None,
        // In a crossfade the segment that is louder at `t` gives the picture.
        Place::Overlap { before, after } => {
            if edit.gain(before, t) > edit.gain(after, t) { edit.offsets[before] } else { edit.offsets[after] }
        }
    };
    let s = render::second_time(mode, ratio, t, offset);
    (s >= 0.0).then_some(s)
}

/// Size of the pictures: `OUT_LINES` lines (not more than the source), the width from the display aspect ratio
/// (the source's aspect ratio times the sample aspect ratio), both even.
pub fn out_size(info: &VideoInfo) -> (u32, u32) {
    let h = (OUT_LINES.min(info.height) & !1).max(2);
    let dar = info.width as f64 * info.sar.0 as f64 / (info.height as f64 * info.sar.1 as f64);
    let w = (((h as f64 * dar) / 2.0).round() as u32 * 2).max(2);
    (w, h)
}

/// What one ffmpeg process delivers: the pictures `n ..` as slots `0 ..` (see the module comment).
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// Picture of slot 0.
    pub n: i64,
    /// `-ss`, seconds of the container.
    pub seek: f64,
    /// Pictures before this index are not used.
    pub trusted_from: i64,
    /// Slots to deliver (`None`: until the end).
    pub frames: Option<usize>,
}

/// The run that delivers pictures `first .. first + count` (`None`: until the end of the file).
pub fn plan(info: &VideoInfo, first: i64, count: Option<usize>) -> Plan {
    let f = fps_f64(info);
    // The earliest picture whose seek time is not before the start of the file.
    let n_min = ((info.container_start - info.start) * f - 1e-6).ceil() as i64;
    let n = (first - SKIP).max(n_min);
    let trusted_from = if n > n_min { n + SKIP } else { n };
    Plan {
        n,
        seek: (info.start - info.container_start + n as f64 / f).max(0.0),
        trusted_from: trusted_from.max(0),
        frames: count.map(|c| (first + c as i64 - n).max(1) as usize),
    }
}

/// Pictures to skip ahead when a stream is restarted: what the time to the first picture of the last one
/// (`startup`) would take at the frame rate `fps`, a little more, so the first picture arrives about on time.
pub fn restart_lead(startup: Duration, fps: f64) -> i64 {
    (startup.as_secs_f64() * 1.1 * fps).round() as i64
}

/// A playing stream is restarted when the wanted picture is behind the shown one or far ahead of what was decoded.
pub fn stream_needs_restart(first: i64, shown: Option<i64>, last_received: Option<i64>, ended: bool, want: i64, fps: f64) -> bool {
    if want < first - 1 {
        return true;
    }
    if shown.is_some_and(|s| want + 3 < s) {
        return true;
    }
    !ended && last_received.is_some_and(|l| want as f64 > l as f64 + fps)
}

// ------------------------------------------------------------------------------------------------ frames

/// One picture, rgb24.
pub struct Frame {
    /// Index on the grid.
    pub index: i64,
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

// ------------------------------------------------------------------------------------------------ command lines

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    Mac,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Linux
        }
    }
}

/// A way to decode: the options before `-i` and the filters that bring the pictures to the output size in
/// system memory.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub name: &'static str,
    pub input: Vec<String>,
    pub scale: String,
}

pub fn is_hdr(info: &VideoInfo) -> bool {
    matches!(info.transfer.as_str(), "smpte2084" | "arib-std-b67")
}

/// The decoders to try for `info`, in order: with [`VideoDecoding::Gpu`] the graphics card ones of the platform
/// for every size, then software; with [`VideoDecoding::Cpu`] only software. Software decoding of sources taller
/// than [`TALL`] skips the loop filter.
pub fn candidates(platform: Platform, info: &VideoInfo, out: (u32, u32), decoding: VideoDecoding) -> Vec<Candidate> {
    let (w, h) = out;
    let software = || Candidate {
        name: "software",
        input: if info.height > TALL { vec!["-skip_loop_filter".into(), "all".into()] } else { Vec::new() },
        scale: format!("scale={w}:{h}:flags=bilinear"),
    };
    if decoding == VideoDecoding::Cpu {
        return vec![software()];
    }
    let (nv12, p010) = ("nv12", "p010le");
    let fmt = if info.high_bit_depth { p010 } else { nv12 };
    let hw = |name: &'static str, accel: &str, surface: &str, scale: String| Candidate {
        name,
        input: ["-hwaccel", accel, "-hwaccel_output_format", surface].map(String::from).to_vec(),
        scale: format!("{scale},hwdownload,format={fmt}"),
    };
    let cuda = || hw("cuda", "cuda", "cuda", format!("scale_cuda=w={w}:h={h}:format={fmt}"));
    let d3d12 = || {
        let mut c = hw("d3d12va", "d3d12va", "d3d12", format!("scale_d3d12=w={w}:h={h}"));
        // scale_d3d12 scales the whole decoder surface, which is padded to a multiple of 16: for other sizes the
        // padding would be squeezed into the picture (1080 high: 0.993 too low). hwdownload crops correctly, so
        // those sizes are scaled in software after it.
        if info.width % 16 != 0 || info.height % 16 != 0 {
            c.scale = format!("hwdownload,format={fmt},scale={w}:{h}:flags=bilinear");
        }
        c
    };
    let vaapi = || hw("vaapi", "vaapi", "vaapi", format!("scale_vaapi=w={w}:h={h}:format={}", if info.high_bit_depth { "p010" } else { "nv12" }));
    let vt = || hw("videotoolbox", "videotoolbox", "videotoolbox_vld", format!("scale_vt=w={w}:h={h}"));
    let mut list = match platform {
        // Never add qsv (hevc_qsv): after a seek it labels the pictures with wrong timestamps (3 pictures too
        // early, measured against a full decode), so the frame index of every slot would be wrong. d3d12va,
        // vaapi and cuda use ffmpeg's own parser for the timestamps and are exact.
        Platform::Windows => vec![d3d12(), cuda()],
        Platform::Linux => vec![vaapi(), cuda()],
        Platform::Mac => vec![vt()],
    };
    list.push(software());
    list
}

/// What a candidate is called in the interface.
pub fn decoder_label(name: &str) -> &'static str {
    match name {
        "d3d12va" => "Direct3D 12",
        "cuda" => "CUDA",
        "vaapi" => "VA-API",
        "videotoolbox" => "VideoToolbox",
        _ => tr("processor"),
    }
}

/// ffmpeg's name of the matrix for the `scale` filter's `in_color_matrix`; `None` for RGB sources.
fn scale_matrix(info: &VideoInfo) -> Option<&'static str> {
    match info.matrix.as_str() {
        "gbr" | "rgb" => None,
        "bt709" => Some("bt709"),
        "smpte170m" | "bt470bg" => Some("bt601"),
        "smpte240m" => Some("smpte240m"),
        "fcc" => Some("fcc"),
        "bt2020nc" | "bt2020c" => Some("bt2020"),
        _ if info.width >= 1280 || info.height >= 720 => Some("bt709"),
        _ => Some("bt601"),
    }
}

/// The filters after the scaling: to rgb24, with the tone mapping of HDR when `tonemap` (zscale and tonemap
/// exist in this ffmpeg).
pub fn color_filters(info: &VideoInfo, tonemap: bool) -> String {
    if tonemap && is_hdr(info) {
        let matrix = match info.matrix.as_str() {
            "bt709" => "709",
            "bt2020c" => "2020_cl",
            _ => "2020_ncl",
        };
        let primaries = if info.primaries == "bt709" { "709" } else { "2020" };
        let transfer = if info.transfer == "arib-std-b67" { "arib-std-b67" } else { "smpte2084" };
        format!(
            "zscale=tin={transfer}:min={matrix}:pin={primaries}:t=linear:npl=100,format=gbrpf32le,zscale=p=709,\
             tonemap=tonemap=hable:desat=0,zscale=t=709:m=709:r=tv,scale=in_color_matrix=bt709:flags=bilinear,format=rgb24"
        )
    } else {
        match scale_matrix(info) {
            Some(m) => format!("scale=in_color_matrix={m}:flags=bilinear,format=rgb24"),
            None => "format=rgb24".into(),
        }
    }
}

/// The arguments of ffmpeg for one run.
pub fn ffmpeg_args(path: &Path, info: &VideoInfo, plan: &Plan, cand: &Candidate, tonemap: bool) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-hide_banner", "-v", "error", "-nostdin"].map(OsString::from).to_vec();
    a.extend(cand.input.iter().map(OsString::from));
    a.push("-ss".into());
    a.push(format!("{:.6}", plan.seek).into());
    a.push("-i".into());
    a.push(path.into());
    a.extend(["-map".into(), format!("0:{}", info.stream_index).into(), "-an".into(), "-sn".into(), "-dn".into()]);
    let mut vf = format!("fps={}/{}:round=near,", info.fps.0, info.fps.1);
    vf += &cand.scale;
    vf.push(',');
    vf += &color_filters(info, tonemap);
    a.push("-vf".into());
    a.push(vf.into());
    if let Some(n) = plan.frames {
        a.extend(["-frames:v".into(), n.to_string().into()]);
    }
    a.extend(["-fps_mode", "cfr", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"].map(OsString::from));
    a
}

// ------------------------------------------------------------------------------------------------ running

/// What is known about the graphics card decoders of a codec in this session.
#[derive(Default)]
struct HwMemory {
    picked: Option<&'static str>,
    failed: Vec<&'static str>,
}

fn memory() -> &'static Mutex<HashMap<String, HwMemory>> {
    static M: OnceLock<Mutex<HashMap<String, HwMemory>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The candidate that delivered the latest used picture (for the interface).
fn used() -> &'static Mutex<Option<&'static str>> {
    static U: OnceLock<Mutex<Option<&'static str>>> = OnceLock::new();
    U.get_or_init(|| Mutex::new(None))
}

/// Counts the changes of video, file or decoding setting: a run of an older epoch does not set [`used`].
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// The current epoch, for a new [`Spec`].
pub fn epoch() -> u64 {
    EPOCH.load(Ordering::Acquire)
}

/// The decoder in use now: "Direct3D 12", "CUDA", "VA-API", "VideoToolbox" or "processor"; `None` before the
/// first used picture (or after [`clear_in_use`]).
pub fn decoder_in_use() -> Option<&'static str> {
    (*used().lock().unwrap()).map(decoder_label)
}

/// The video was closed or another file, player or decoding was chosen: no name stays, and the runs of
/// before do not set one any more.
pub fn clear_in_use() {
    let mut u = used().lock().unwrap();
    EPOCH.fetch_add(1, Ordering::AcqRel);
    *u = None;
}

/// A run delivered its first used picture.
fn set_in_use(epoch: u64, name: &'static str) {
    let mut u = used().lock().unwrap();
    if EPOCH.load(Ordering::Acquire) == epoch {
        *u = Some(name);
    }
}

/// Forgets which decoders failed or were picked (the decoding setting changed).
pub fn forget_decoders() {
    memory().lock().unwrap().clear();
    clear_in_use();
}

/// The candidates to try now: the remembered one (then software), else those not given up yet.
fn usable(codec: &str, list: Vec<Candidate>) -> Vec<Candidate> {
    let mem = memory().lock().unwrap();
    let Some(m) = mem.get(codec) else { return list };
    match m.picked {
        Some(name) => list.into_iter().filter(|c| c.name == name || c.name == "software").collect(),
        None => list.into_iter().filter(|c| !m.failed.contains(&c.name)).collect(),
    }
}

fn remember(codec: &str, name: &'static str, delivered: bool) {
    let mut mem = memory().lock().unwrap();
    let m = mem.entry(codec.to_owned()).or_default();
    if delivered {
        m.picked = Some(name);
    } else if name != "software" && !m.failed.contains(&name) {
        m.failed.push(name);
        if m.picked == Some(name) {
            m.picked = None;
        }
    }
}

/// Whether this ffmpeg has the filters of the HDR conversion (asked once per ffmpeg).
pub fn tonemap_available(ffmpeg: &Path) -> bool {
    static KNOWN: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    let known = KNOWN.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(v) = known.lock().unwrap().get(ffmpeg) {
        return *v;
    }
    let out = ffmpeg::command(ffmpeg).args(["-hide_banner", "-filters"]).stdout(Stdio::piped()).stderr(Stdio::null()).output();
    let ok = out.is_ok_and(|o| {
        let text = String::from_utf8_lossy(&o.stdout);
        let has = |name: &str| text.lines().any(|l| l.split_whitespace().nth(1) == Some(name));
        has("zscale") && has("tonemap")
    });
    known.lock().unwrap().insert(ffmpeg.to_path_buf(), ok);
    ok
}

/// What a run needs to know about the file.
#[derive(Clone)]
pub struct Spec {
    pub ffmpeg: PathBuf,
    pub path: PathBuf,
    pub info: Arc<VideoInfo>,
    pub out: (u32, u32),
    pub platform: Platform,
    pub decoding: VideoDecoding,
    /// See [`epoch`].
    pub epoch: u64,
}

/// Stops a process from another thread.
pub struct Killer {
    cancel: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl Killer {
    pub fn new() -> Self {
        Self { cancel: AtomicBool::new(false), child: Mutex::new(None) }
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    /// Stops the run: the process is killed and nothing new is started.
    pub fn kill(&self) {
        self.cancel.store(true, Ordering::Release);
        self.kill_child();
    }

    fn kill_child(&self) {
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
    }
}

impl Default for Killer {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, PartialEq)]
pub enum RunResult {
    /// The process ended; this many pictures were delivered.
    Done(usize),
    Cancelled,
    Failed(String),
}

/// Reads stderr to the end, keeps the last line.
fn drain_stderr(err: Option<std::process::ChildStderr>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut e) = err {
            let mut buf = Vec::new();
            let _ = e.read_to_end(&mut buf);
            let s = String::from_utf8_lossy(&buf);
            text = s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().chars().take(160).collect();
        }
        text
    })
}

/// Runs ffmpeg for `plan` and gives every picture (index, rgb) to `sink` (which returns false to stop). The
/// candidates are tried in order; the first that delivers a picture in time is used and remembered.
pub fn run(spec: &Spec, plan: &Plan, killer: &Arc<Killer>, sink: &mut dyn FnMut(i64, Vec<u8>) -> bool) -> RunResult {
    let info = &*spec.info;
    let tonemap = is_hdr(info) && tonemap_available(&spec.ffmpeg);
    let list = usable(&info.codec, candidates(spec.platform, info, spec.out, spec.decoding));
    let size = spec.out.0 as usize * spec.out.1 as usize * 3;
    let mut last_error = String::from(tr("ffmpeg delivered no picture"));
    for cand in list {
        if killer.cancelled() {
            return RunResult::Cancelled;
        }
        let mut cmd = ffmpeg::command(&spec.ffmpeg);
        cmd.args(ffmpeg_args(&spec.path, info, plan, &cand, tonemap)).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return RunResult::Failed(trf!("cannot run ffmpeg: {error}", error = e)),
        };
        let mut stdout = child.stdout.take().unwrap();
        let err = drain_stderr(child.stderr.take());
        *killer.child.lock().unwrap() = Some(child);
        if killer.cancelled() {
            killer.kill_child();
        }
        // The watchdog gives up the candidate that delivers nothing in time.
        let got_first = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));
        let timeout = if cand.name == "software" { SW_TIMEOUT } else { HW_TIMEOUT };
        let watchdog = {
            let (got_first, finished, timed_out, killer) = (got_first.clone(), finished.clone(), timed_out.clone(), killer.clone());
            std::thread::spawn(move || {
                let started = Instant::now();
                while !finished.load(Ordering::Acquire) && !got_first.load(Ordering::Acquire) {
                    if started.elapsed() > timeout {
                        timed_out.store(true, Ordering::Release);
                        killer.kill_child();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
            })
        };
        let mut delivered = 0usize;
        let mut stopped_by_sink = false;
        let mut slot = plan.n;
        let mut marked = false;
        loop {
            let mut buf = vec![0u8; size];
            if stdout.read_exact(&mut buf).is_err() {
                break;
            }
            if delivered == 0 {
                got_first.store(true, Ordering::Release);
            }
            delivered += 1;
            let index = slot;
            slot += 1;
            if index < plan.trusted_from {
                continue;
            }
            if !marked && !killer.cancelled() {
                // The first picture that is used: the name is there during playing and after a later cancel.
                marked = true;
                set_in_use(spec.epoch, cand.name);
            }
            if !sink(index, buf) {
                stopped_by_sink = true;
                break;
            }
        }
        finished.store(true, Ordering::Release);
        let _ = watchdog.join();
        let child = killer.child.lock().unwrap().take();
        if let Some(mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }
        drop(stdout);
        let msg = err.join().unwrap_or_default();
        if killer.cancelled() {
            return RunResult::Cancelled;
        }
        if delivered > 0 || stopped_by_sink {
            remember(&info.codec, cand.name, true);
            return RunResult::Done(delivered);
        }
        if msg.is_empty() && !timed_out.load(Ordering::Acquire) {
            // The file has nothing there (a seek past the end): not the decoder's fault.
            return RunResult::Done(0);
        }
        remember(&info.codec, cand.name, false);
        if !msg.is_empty() {
            last_error = msg;
        } else {
            let decoder = if cand.name == "software" { tr("software") } else { cand.name };
            last_error = trf!("{decoder} gave no picture in {seconds} s", decoder, seconds = timeout.as_secs());
        }
    }
    RunResult::Failed(last_error)
}

// ------------------------------------------------------------------------------------------------ stream

enum StreamMsg {
    Frame(Arc<Frame>),
    Error(String),
}

/// One process playing from a start picture on, buffered with back pressure.
pub struct Stream {
    rx: Receiver<StreamMsg>,
    killer: Arc<Killer>,
    first: i64,
    pub started: Instant,
    pending: Option<Arc<Frame>>,
    current: Option<Arc<Frame>>,
    last_received: Option<i64>,
    pub ended: bool,
    pub error: Option<String>,
    fps: f64,
    /// How long the first picture took to arrive.
    pub startup: Option<Duration>,
}

impl Stream {
    /// Starts delivering pictures at picture `first`, `count` of them (`None`: until the end of the file; one
    /// is a still: the process stops after it and does not decode ahead). `from` is the picture that was wanted when it was started (a restart
    /// starts later than that, to arrive on time).
    pub fn start(spec: Spec, first: i64, from: i64, count: Option<usize>, repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx): (SyncSender<StreamMsg>, Receiver<StreamMsg>) = sync_channel(STREAM_BUFFER);
        let killer = Arc::new(Killer::new());
        let fps = fps_f64(&spec.info);
        {
            let killer = killer.clone();
            std::thread::spawn(move || {
                let p = plan(&spec.info, first, count);
                let mut count = 0usize;
                let mut sink = |index: i64, rgb: Vec<u8>| {
                    let f = Arc::new(Frame { index, width: spec.out.0, height: spec.out.1, rgb });
                    if tx.send(StreamMsg::Frame(f)).is_err() {
                        return false;
                    }
                    count += 1;
                    if count == 1 {
                        repaint();
                    }
                    true
                };
                if let RunResult::Failed(msg) = run(&spec, &p, &killer, &mut sink) {
                    let _ = tx.send(StreamMsg::Error(msg));
                    repaint();
                }
            });
        }
        Self { rx, killer, first: from.min(first), started: Instant::now(), pending: None, current: None, last_received: None, ended: false, error: None, fps, startup: None }
    }

    /// Takes in what has arrived: the shown picture is the latest one not after `index`.
    pub fn poll(&mut self, index: i64) -> Option<Arc<Frame>> {
        loop {
            if self.pending.is_none() {
                match self.rx.try_recv() {
                    Ok(StreamMsg::Frame(f)) => {
                        self.startup.get_or_insert_with(|| self.started.elapsed());
                        self.last_received = Some(f.index);
                        self.pending = Some(f);
                    }
                    Ok(StreamMsg::Error(e)) => {
                        self.error = Some(e);
                        continue;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.ended = true;
                        break;
                    }
                }
            }
            match self.pending.take() {
                Some(f) if f.index <= index => self.current = Some(f),
                Some(f) => {
                    self.pending = Some(f);
                    break;
                }
                None => {}
            }
        }
        self.current.clone()
    }

    /// The first picture (or the end or an error) has arrived.
    pub fn ready(&mut self) -> bool {
        if self.current.is_some() || self.pending.is_some() || self.ended || self.error.is_some() {
            return true;
        }
        self.poll(i64::MIN);
        self.pending.is_some() || self.ended || self.error.is_some()
    }

    pub fn needs_restart(&self, want: i64) -> bool {
        self.started.elapsed() > Duration::from_millis(500)
            && stream_needs_restart(self.first, self.current.as_ref().map(|f| f.index), self.last_received, self.ended, want, self.fps)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.killer.kill();
    }
}

// ------------------------------------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    pub fn info(fps: (u32, u32)) -> VideoInfo {
        VideoInfo {
            stream_index: 0,
            codec: "h264".into(),
            width: 1920,
            height: 1080,
            sar: (1, 1),
            fps,
            start: 0.0,
            container_start: 0.0,
            audio_start: 0.0,
            transfer: String::new(),
            primaries: String::new(),
            matrix: String::new(),
            high_bit_depth: false,
            duration: Some(10.0),
        }
    }

    #[test]
    fn frame_index_on_the_grid() {
        for fps in [(24000, 1001), (24, 1), (25, 1), (30000, 1001)] {
            let i = info(fps);
            let f = fps_f64(&i);
            for k in [0i64, 1, 2, 47, 100, 1439, 86_399] {
                assert_eq!(frame_index(&i, k as f64 / f), Some(k), "{fps:?} frame {k}");
                // Half a frame later and just before the next one it is still this one.
                assert_eq!(frame_index(&i, (k as f64 + 0.5) / f), Some(k));
                assert_eq!(frame_index(&i, (k as f64 + 0.97) / f), Some(k));
                assert_eq!(frame_source_time(&i, k), k as f64 / f);
            }
        }
        // Before the first picture.
        assert_eq!(frame_index(&info((25, 1)), -0.1), None);
    }

    #[test]
    fn audio_and_video_start_offsets() {
        // The audio starts 1 s after the video start: its sample 0 is at stream time 1.0, picture 24 (25 fps).
        let mut i = info((25, 1));
        i.audio_start = 1.0;
        assert_eq!(frame_index(&i, 0.0), Some(25));
        assert_eq!(frame_index(&i, 0.5), Some(37));
        assert!((frame_source_time(&i, 25) - 0.0).abs() < 1e-12);
        // The video starts 1 s after the audio: until source time 1.0 there is no picture.
        let mut i = info((25, 1));
        i.start = 1.0;
        assert_eq!(frame_index(&i, 0.0), None);
        assert_eq!(frame_index(&i, 0.999), None);
        assert_eq!(frame_index(&i, 1.0), Some(0));
        assert_eq!(frame_index(&i, 1.5), Some(12));
        // Both late by the same amount: as if nothing was late.
        let mut i = info((25, 1));
        i.start = 3.0;
        i.audio_start = 3.0;
        i.container_start = 3.0;
        assert_eq!(frame_index(&i, 2.0), Some(50));
    }

    #[test]
    fn plans_land_on_the_grid() {
        let f = 24000.0 / 1001.0;
        let mut i = info((24000, 1001));
        // Seek time is the grid time of picture n, container time.
        let p = plan(&i, 100, Some(24));
        assert_eq!((p.n, p.trusted_from, p.frames), (98, 100, Some(26)));
        assert!((p.seek - 98.0 / f).abs() < 1e-9);
        // Start of the file: slot 0 is picture 0, nothing is skipped.
        let p = plan(&i, 1, Some(10));
        assert_eq!((p.n, p.trusted_from, p.frames), (0, 0, Some(11)));
        assert_eq!(p.seek, 0.0);
        // Video 1.5 s after the container start: the seek is relative to the container.
        i.start = 1.5;
        i.container_start = 1.0;
        let p = plan(&i, 50, None);
        assert_eq!(p.n, 48);
        assert!((p.seek - (0.5 + 48.0 / f)).abs() < 1e-9);
        assert_eq!(p.frames, None);
        // Earliest picture whose seek time is not negative: -12 (0.5 s early) is not possible, the seek would be 0.
        i.start = 1.0;
        i.container_start = 1.5; // (cannot happen, but must not give a negative seek)
        assert!(plan(&i, 0, Some(5)).seek >= 0.0);
    }

    #[test]
    fn size_with_aspect_ratio() {
        let mut i = info((25, 1));
        assert_eq!(out_size(&i), (854, 480));
        i.width = 3840;
        i.height = 2160;
        assert_eq!(out_size(&i), (854, 480));
        // Anamorphic 720x576 with SAR 16:11 is 4:3 wide: 1.9... times larger than it is.
        i.width = 720;
        i.height = 576;
        i.sar = (16, 11);
        assert_eq!(out_size(&i), (872, 480));
        // Never larger than the source.
        i.width = 320;
        i.height = 240;
        i.sar = (1, 1);
        assert_eq!(out_size(&i), (320, 240));
        // Odd sizes are made even.
        i.width = 333;
        i.height = 201;
        let (w, h) = out_size(&i);
        assert!(w % 2 == 0 && h % 2 == 0 && h <= 201);
        // Portrait.
        i.width = 1080;
        i.height = 1920;
        assert_eq!(out_size(&i), (270, 480));
    }

    fn text(args: &[OsString]) -> String {
        args.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn every_size_tries_the_graphics_card_first() {
        let mut i = info((25, 1));
        for height in [240, 720, 1080, 1088, 1089, 2160] {
            i.height = height;
            let names = |p| candidates(p, &i, (854, 480), VideoDecoding::Gpu).iter().map(|c| c.name).collect::<Vec<_>>();
            assert_eq!(names(Platform::Windows), ["d3d12va", "cuda", "software"], "{height}");
            assert_eq!(names(Platform::Linux), ["vaapi", "cuda", "software"], "{height}");
            assert_eq!(names(Platform::Mac), ["videotoolbox", "software"], "{height}");
            // The loop filter is skipped only by software decoding of sources above 1088 lines.
            let soft = candidates(Platform::Linux, &i, (854, 480), VideoDecoding::Gpu).pop().unwrap();
            assert_eq!(soft.input.is_empty(), height <= TALL, "{height}");
            let cpu = candidates(Platform::Windows, &i, (854, 480), VideoDecoding::Cpu);
            assert_eq!(cpu.len(), 1, "{height}");
            assert_eq!(cpu[0], soft, "{height}");
        }
        assert_eq!(decoder_label("d3d12va"), "Direct3D 12");
        assert_eq!(decoder_label("software"), "processor");
    }

    fn tall(bits10: bool) -> VideoInfo {
        let mut i = info((24000, 1001));
        i.width = 3840;
        i.height = 2160;
        i.high_bit_depth = bits10;
        i.codec = "hevc".into();
        i
    }

    #[test]
    fn graphics_card_candidates_in_order_per_platform() {
        let names = |p| candidates(p, &tall(true), (854, 480), VideoDecoding::Gpu).iter().map(|c| c.name).collect::<Vec<_>>();
        assert_eq!(names(Platform::Windows), ["d3d12va", "cuda", "software"]);
        assert_eq!(names(Platform::Linux), ["vaapi", "cuda", "software"]);
        assert_eq!(names(Platform::Mac), ["videotoolbox", "software"]);
        let w = candidates(Platform::Windows, &tall(true), (854, 480), VideoDecoding::Gpu);
        assert_eq!(w[0].input, ["-hwaccel", "d3d12va", "-hwaccel_output_format", "d3d12"]);
        assert_eq!(w[0].scale, "scale_d3d12=w=854:h=480,hwdownload,format=p010le");
        assert_eq!(w[1].scale, "scale_cuda=w=854:h=480:format=p010le,hwdownload,format=p010le");
        assert_eq!(w[2].input, ["-skip_loop_filter", "all"]);
        // qsv is never a candidate (its timestamps after a seek are wrong).
        for p in [Platform::Windows, Platform::Linux, Platform::Mac] {
            assert!(candidates(p, &tall(true), (854, 480), VideoDecoding::Gpu).iter().all(|c| c.name != "qsv"));
        }
        let eight = candidates(Platform::Windows, &tall(false), (854, 480), VideoDecoding::Gpu);
        assert_eq!(eight[1].scale, "scale_cuda=w=854:h=480:format=nv12,hwdownload,format=nv12");
        let l = candidates(Platform::Linux, &tall(false), (854, 480), VideoDecoding::Gpu);
        assert_eq!(l[0].scale, "scale_vaapi=w=854:h=480:format=nv12,hwdownload,format=nv12");
        let m = candidates(Platform::Mac, &tall(false), (854, 480), VideoDecoding::Gpu);
        assert_eq!(m[0].scale, "scale_vt=w=854:h=480,hwdownload,format=nv12");
    }

    #[test]
    fn d3d12_scales_in_software_unless_the_size_is_a_multiple_of_16() {
        let scale = |w: u32, h: u32, ten: bool| {
            let mut i = tall(ten);
            (i.width, i.height) = (w, h);
            candidates(Platform::Windows, &i, (854, 480), VideoDecoding::Gpu).remove(0).scale
        };
        for (fmt, ten) in [("nv12", false), ("p010le", true)] {
            let hw = format!("scale_d3d12=w=854:h=480,hwdownload,format={fmt}");
            let sw = format!("hwdownload,format={fmt},scale=854:480:flags=bilinear");
            assert_eq!(scale(3840, 2160, ten), hw);
            assert_eq!(scale(1280, 720, ten), hw);
            assert_eq!(scale(1920, 1080, ten), sw);
            assert_eq!(scale(1920, 804, ten), sw);
            assert_eq!(scale(1916, 1080, ten), sw);
        }
        // The other candidates are unchanged for such sizes.
        let mut i = tall(false);
        (i.width, i.height) = (1920, 1080);
        let w = candidates(Platform::Windows, &i, (854, 480), VideoDecoding::Gpu);
        assert_eq!(w[1].scale, "scale_cuda=w=854:h=480:format=nv12,hwdownload,format=nv12");
        // The color filters after it see the same format and size as before.
        let a = text(&ffmpeg_args(Path::new("a.mkv"), &i, &plan(&i, 0, Some(10)), &w[0], false));
        assert!(a.contains("hwdownload,format=nv12,scale=854:480:flags=bilinear,scale=in_color_matrix=bt709"), "{a}");
    }

    #[test]
    fn command_lines() {
        let i = info((24000, 1001));
        let cand = &candidates(Platform::Linux, &i, (854, 480), VideoDecoding::Cpu)[0];
        let p = plan(&i, 100, Some(24));
        let a = text(&ffmpeg_args(Path::new("/x/a.mkv"), &i, &p, cand, false));
        assert!(a.starts_with("-hide_banner -v error -nostdin -ss 4.087417 -i /x/a.mkv -map 0:0 -an -sn -dn -vf "), "{a}");
        assert!(a.contains("fps=24000/1001:round=near,scale=854:480:flags=bilinear,scale=in_color_matrix=bt709:flags=bilinear,format=rgb24"), "{a}");
        assert!(a.ends_with("-frames:v 26 -fps_mode cfr -f rawvideo -pix_fmt rgb24 pipe:1"), "{a}");
        // Playing: no frame count.
        let a = text(&ffmpeg_args(Path::new("/x/a.mkv"), &i, &plan(&i, 100, None), cand, false));
        assert!(!a.contains("-frames:v"), "{a}");
        // A graphics card candidate puts its options before -i.
        let t = tall(true);
        let c = candidates(Platform::Windows, &t, (854, 480), VideoDecoding::Gpu);
        let a = text(&ffmpeg_args(Path::new("a.mkv"), &t, &plan(&t, 0, Some(10)), &c[0], false));
        assert!(a.contains("-nostdin -hwaccel d3d12va -hwaccel_output_format d3d12 -ss 0.000000 -i a.mkv"), "{a}");
        assert!(a.contains("fps=24000/1001:round=near,scale_d3d12=w=854:h=480,hwdownload,format=p010le,scale=in_color_matrix=bt709"), "{a}");
    }

    #[test]
    fn hdr_is_scaled_first_then_tone_mapped() {
        let mut t = tall(true);
        t.transfer = "smpte2084".into();
        t.primaries = "bt2020".into();
        t.matrix = "bt2020nc".into();
        let cand = &candidates(Platform::Linux, &t, (854, 480), VideoDecoding::Gpu).last().unwrap().clone();
        let a = text(&ffmpeg_args(Path::new("a.mkv"), &t, &plan(&t, 0, Some(10)), cand, true));
        let scale = a.find("scale=854:480").unwrap();
        let z = a.find("zscale=tin=smpte2084:min=2020_ncl:pin=2020:t=linear").unwrap();
        assert!(scale < z, "{a}");
        assert!(a.contains("tonemap=tonemap=hable"), "{a}");
        assert!(a.contains("-skip_loop_filter all"), "{a}");
        // Without the filters the picture is shown unconverted (the matrix of the stream for rgb).
        let a = text(&ffmpeg_args(Path::new("a.mkv"), &t, &plan(&t, 0, Some(10)), cand, false));
        assert!(!a.contains("zscale") && a.contains("in_color_matrix=bt2020"), "{a}");
        // HLG.
        t.transfer = "arib-std-b67".into();
        assert!(color_filters(&t, true).contains("tin=arib-std-b67"));
        // SDR is never tone mapped.
        assert!(!color_filters(&info((25, 1)), true).contains("zscale"));
    }

    #[test]
    fn matrix_of_untagged_sources_follows_the_size() {
        let mut i = info((25, 1));
        assert_eq!(scale_matrix(&i), Some("bt709"));
        i.width = 720;
        i.height = 576;
        assert_eq!(scale_matrix(&i), Some("bt601"));
        i.matrix = "gbr".into();
        assert_eq!(scale_matrix(&i), None);
        i.matrix = "bt470bg".into();
        assert_eq!(scale_matrix(&i), Some("bt601"));
    }

    #[test]
    fn stream_restarts_only_when_it_has_to() {
        let f = 24.0;
        // Normal playing: the wanted picture is just ahead of the shown one.
        assert!(!stream_needs_restart(100, Some(110), Some(130), false, 112, f));
        // Slightly behind the shown picture (jitter of the heard time).
        assert!(!stream_needs_restart(100, Some(110), Some(130), false, 108, f));
        // Jumped back (a cut of the second track).
        assert!(stream_needs_restart(100, Some(110), Some(130), false, 90, f));
        assert!(stream_needs_restart(100, None, None, false, 50, f));
        // Jumped far ahead of what was decoded, or the decoder is more than a second behind.
        assert!(stream_needs_restart(100, Some(110), Some(130), false, 200, f));
        // A little ahead: wait for the decoder.
        assert!(!stream_needs_restart(100, Some(110), Some(130), false, 150, f));
        // Nothing decoded yet: wait.
        assert!(!stream_needs_restart(100, None, None, false, 130, f));
        // The file ended: a later wanted picture is the last one.
        assert!(!stream_needs_restart(100, Some(300), Some(300), true, 400, f));
    }

    #[test]
    fn restarts_skip_ahead_by_the_startup_time() {
        assert_eq!(restart_lead(Duration::ZERO, 24.0), 0);
        assert_eq!(restart_lead(Duration::from_secs(2), 25.0), 55);
        assert_eq!(restart_lead(Duration::from_millis(8000), 24000.0 / 1001.0), 211);
    }

    #[test]
    fn second_track_time_follows_the_edit() {
        let mut e = Edit::new(0.0);
        // One cut at 5 s; the second segment is read 0.2 s later, no gap.
        e.split(5.0, 0.01, crate::cut::GapFill::default()).unwrap();
        e.offsets[0] = 0.5;
        e.offsets[1] = 0.7;
        let m = StretchMode::Untouched;
        assert_eq!(timeline_to_source(0, 3.0, &e, m, 1.0), Some(3.0));
        assert_eq!(timeline_to_source(1, 3.0, &e, m, 1.0), Some(3.5));
        assert_eq!(timeline_to_source(1, 8.0, &e, m, 1.0), Some(8.7));
        // Before 0: black.
        assert_eq!(timeline_to_source(0, -0.5, &e, m, 1.0), None);
        assert_eq!(timeline_to_source(1, -0.5, &e, m, 1.0), None);
        // Resample: the source runs at the speed ratio.
        let r = timeline_to_source(1, 8.0, &e, StretchMode::Resample, 25.0 / 24.0).unwrap();
        assert!((r - 8.7 * 25.0 / 24.0).abs() < 1e-12);
    }

    #[test]
    fn second_track_is_black_in_gaps_and_outside_head_and_tail() {
        let m = StretchMode::Untouched;
        let mut e = Edit::new(0.0);
        e.split(5.0, 0.01, crate::cut::GapFill::default()).unwrap();
        // Segment 1 starts 1 s later than segment 0 ends: gap from 5 to 6 (offset -1).
        e.offsets[1] = -1.0;
        assert!(matches!(e.locate(5.5), Place::Gap { .. }));
        assert_eq!(timeline_to_source(1, 5.5, &e, m, 1.0), None);
        assert_eq!(timeline_to_source(1, 4.9, &e, m, 1.0), Some(4.9));
        assert_eq!(timeline_to_source(1, 6.5, &e, m, 1.0), Some(5.5));
        // The original has no gaps.
        assert_eq!(timeline_to_source(0, 5.5, &e, m, 1.0), Some(5.5));
        // Outside head and tail.
        let mut e = Edit::new(0.0);
        e.split(2.0, 0.01, crate::cut::GapFill::default()).unwrap();
        e.split(4.0, 0.01, crate::cut::GapFill::default()).unwrap();
        e.delete_segment(0, false, 10.0).unwrap();
        assert_eq!(timeline_to_source(1, 1.0, &e, m, 1.0), None);
        assert!(timeline_to_source(1, 3.0, &e, m, 1.0).is_some());
        let mut e = Edit::new(0.0);
        e.split(2.0, 0.01, crate::cut::GapFill::default()).unwrap();
        e.split(4.0, 0.01, crate::cut::GapFill::default()).unwrap();
        e.delete_segment(2, false, 10.0).unwrap();
        assert_eq!(timeline_to_source(1, 4.5, &e, m, 1.0), None);
        assert!(timeline_to_source(1, 3.0, &e, m, 1.0).is_some());
    }

    // ---------------------------------------------------------------------------------- with ffmpeg

    use crate::ffmpeg::Tools;

    fn tools() -> Option<Tools> {
        ffmpeg::locate(crate::config::ToolsMode::Auto, "", "")
    }

    /// A 6 s test file: picture `n` is 8 bit blocks of the binary number n (white and black), so the picture says
    /// which one it is. The video starts `vshift` seconds, the audio `ashift` seconds into the container.
    fn make_file(tools: &Tools, dir: &Path, name: &str, fps: &str, vshift: f64, ashift: f64) -> Option<PathBuf> {
        let out = dir.join(name);
        let src = format!("color=c=black:s=320x240:r={fps}:d=6,geq=lum='16+219*mod(floor(N/pow(2,floor(X/16))),2)':cb=128:cr=128,format=yuv420p");
        let status = ffmpeg::command(&tools.ffmpeg)
            .args(["-v", "error", "-y", "-itsoffset", &vshift.to_string(), "-f", "lavfi", "-i", &src])
            .args(["-itsoffset", &ashift.to_string(), "-f", "lavfi", "-i", "sine=f=440:d=6"])
            .args(["-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-preset", "ultrafast", "-g", "12", "-c:a", "aac"])
            .arg(&out)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        status.success().then_some(out)
    }

    /// The number a test picture shows.
    fn number(f: &Frame) -> i64 {
        let row = (f.height as usize / 2) * f.width as usize * 3;
        (0..8).map(|b| {
            let x = b * 16 + 8;
            let g = f.rgb[row + x * 3 + 1];
            if g > 128 { 1i64 << b } else { 0 }
        }).sum()
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hdsync-video-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spec_of(tools: &Tools, file: &Path) -> Spec {
        let info = ffmpeg::probe_video(tools, file, 0).unwrap().expect("video");
        Spec { ffmpeg: tools.ffmpeg.clone(), path: file.to_path_buf(), out: out_size(&info), info: Arc::new(info), platform: Platform::current(), decoding: VideoDecoding::Cpu, epoch: epoch() }
    }

    fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "timeout");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The picture a player shows at source time `s` for a file made with these shifts: picture n is at
    /// `vshift + n / fps` (stream time), the audio's sample 0 at `ashift`.
    fn expected(s: f64, fps: f64, vshift: f64, ashift: f64) -> Option<i64> {
        let n = ((s + ashift - vshift) * fps + 0.01).floor();
        (n >= 0.0).then_some(n as i64)
    }

    /// A still: a stream of one picture started at `idx`, which ends its process by itself.
    fn still(spec: &Spec, idx: i64) -> Arc<Frame> {
        let mut stream = Stream::start(spec.clone(), idx, idx, Some(1), Arc::new(|| {}));
        let f = wait_for(|| stream.poll(idx));
        assert_eq!(f.index, idx);
        // Nothing more comes: the process has ended after the one picture.
        wait_for(|| {
            stream.poll(idx + 1000);
            stream.ended.then_some(())
        });
        f
    }

    #[test]
    fn stills_show_the_picture_a_player_shows_also_with_late_audio_or_video() {
        let Some(tools) = tools() else {
            println!("skipped: ffmpeg not found");
            return;
        };
        let dir = test_dir("stills");
        let mut made = 0;
        for (fps_text, fps) in [("24000/1001", 24000.0 / 1001.0), ("24", 24.0), ("25", 25.0), ("30000/1001", 30000.0 / 1001.0)] {
            for (vshift, ashift) in [(0.0, 0.0), (0.0, 1.0), (1.0, 0.0), (1.5, 1.0)] {
                let name = format!("t_{}_{vshift}_{ashift}.mkv", fps_text.replace('/', "_"));
                let Some(file) = make_file(&tools, &dir, &name, fps_text, vshift, ashift) else {
                    println!("skipped: cannot make test files (libx264?)");
                    return;
                };
                made += 1;
                let spec = spec_of(&tools, &file);
                let info = spec.info.clone();
                // ffmpeg puts the first picture up to a frame after the asked-for offset; the probed times are the truth.
                assert!((info.start - vshift).abs() < 0.1 && (info.audio_start - ashift).abs() < 0.03, "{name}: {info:?}");
                let (vshift, ashift) = (info.start, info.audio_start);
                // Times in the middle of a picture's interval (the container's millisecond timestamps make the exact
                // start of an interval uncertain by a millisecond).
                let middle = |s: f64| ((s + ashift - vshift) * fps).floor().max(-1.0) / fps + 0.5 / fps - ashift + vshift;
                for s in [0.0, 0.37, 1.0, 1.001, 1.5, 2.249, 3.21, 4.0, 4.9].map(middle) {
                    let Some(idx) = frame_index(&info, s) else {
                        assert_eq!(expected(s, fps, vshift, ashift), None, "{name} at {s}");
                        continue;
                    };
                    let f = still(&spec, idx);
                    assert_eq!(Some(number(&f)), expected(s, fps, vshift, ashift), "{name} at source time {s} (index {idx})");
                }
            }
        }
        assert_eq!(made, 16);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stream_delivers_consecutive_pictures_and_stops_with_its_process() {
        let Some(tools) = tools() else {
            println!("skipped: ffmpeg not found");
            return;
        };
        let dir = test_dir("stream");
        let Some(file) = make_file(&tools, &dir, "s.mkv", "24000/1001", 0.5, 0.0) else {
            println!("skipped: cannot make test files (libx264?)");
            return;
        };
        let spec = spec_of(&tools, &file);
        let mut stream = Stream::start(spec.clone(), 30, 30, None, Arc::new(|| {}));
        wait_for(|| stream.ready().then_some(()));
        let mut seen = Vec::new();
        wait_for(|| {
            let f = stream.poll(30 + 60).filter(|f| f.index >= 30 + 59)?;
            seen.push(f.index);
            Some(())
        });
        // Pull the pictures one by one: index and picture number agree (the video starts 0.5 s late: no number
        // is missing in the file, the indexes are the numbers).
        let mut stream2 = Stream::start(spec, 40, 40, None, Arc::new(|| {}));
        for want in 40..80 {
            let f = wait_for(|| stream2.poll(want).filter(|f| f.index == want));
            assert_eq!(number(&f), want, "picture {want}");
        }
        let pid = stream2.killer.child.lock().unwrap().as_ref().map(|c| c.id()).expect("a running process");
        drop(stream2);
        drop(stream);
        // Killed and reaped: nothing is left under that process id.
        wait_for(|| (!Path::new(&format!("/proc/{pid}")).exists() || !cfg!(target_os = "linux")).then_some(()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
