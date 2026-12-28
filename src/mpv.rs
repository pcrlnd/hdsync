//! mpv as a second video player: finding it, starting it, talking to it through its JSON IPC, and the logic that
//! tells hdsync's own commands from the user's actions in mpv and keeps mpv's picture in step with hdsync's
//! sound. No egui code here; `app/mpv_bridge.rs` is the app's side.
//!
//! Time. mpv's time (`rebase-start-time` is on by default) is the stream time minus the container's start time,
//! so source time `s` is mpv time `s + audio_start - container_start` (see `video.rs` for the pictures' grid).
//!
//! IPC. One thread owns the connection and the process: it writes the commands, polls for data (1 ms while
//! playing, 10 ms idle; a blocking read of a synchronous Windows pipe handle would block the writes, so the pipe
//! is peeked first), splits the lines, stamps every message with the moment it was read and passes it on.

use crate::ffmpeg::{self, VideoInfo};
use crate::i18n::trf;
use crate::video;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long the connection to a starting mpv is tried.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a quitting mpv gets before it is killed.
pub const QUIT_GRACE: Duration = Duration::from_secs(1);
/// Properties observed (the ids of `observe_property`).
const OBSERVED: [(u64, &str); 6] = [
    (1, "time-pos"),
    (2, "pause"),
    (3, "speed"),
    (4, "eof-reached"),
    (5, "options/video-sync"),
    (6, "display-fps"),
];

/// How long after `time-pos` reported a picture it is visible on the screen, in seconds. Measured on a Windows PC
/// (mpv 0.41, gpu-next, 60 Hz display) against the real screen: with `video-sync=audio` the picture was visible 50 ms
/// after `time-pos` changed (two runs: 48 and 50 ms), with `video-sync=display-resample` 66 ms (4 display
/// refreshes). `display_fps` (mpv's `display-fps`) is `None` when unknown.
pub fn display_lead(video_sync: &str, display_fps: Option<f64>) -> f64 {
    if video_sync.starts_with("display-") {
        match display_fps {
            Some(f) if (20.0..=500.0).contains(&f) => 4.0 / f,
            _ => 0.066,
        }
    } else {
        0.050
    }
}

// ------------------------------------------------------------------------------------------------ finding mpv

fn mpv_name(windows: bool) -> &'static str {
    if windows { "mpv.exe" } else { "mpv" }
}

fn is_program(p: &Path, windows: bool) -> bool {
    let Ok(meta) = std::fs::metadata(p) else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    if !windows {
        use std::os::unix::fs::PermissionsExt;
        return meta.permissions().mode() & 0o111 != 0;
    }
    let _ = windows;
    true
}

/// mpv in the folder `dir`: `mpv` (`mpv.exe`); on Windows also a `mpv.com` there stands for the `mpv.exe` next
/// to it (or next to the file it links to, as with Chocolatey's shim).
fn in_dir(dir: &Path, windows: bool) -> Option<PathBuf> {
    let exe = dir.join(mpv_name(windows));
    if is_program(&exe, windows) {
        return Some(exe);
    }
    if windows {
        let com = dir.join("mpv.com");
        if com.is_file() {
            let real = std::fs::canonicalize(&com).ok()?;
            let exe = real.parent()?.join("mpv.exe");
            return is_program(&exe, true).then_some(exe);
        }
    }
    None
}

/// The first mpv of: the configured file or folder, the folders of `path_dirs`, then the `extra` folders and files
/// (the registry's answer on Windows, the usual places elsewhere). `windows` selects the file names.
#[cfg(test)]
pub fn find_in(configured: &str, path_dirs: &[PathBuf], extra: &[PathBuf], windows: bool) -> Option<PathBuf> {
    find_in_used(configured, path_dirs, extra, windows).map(|f| f.0)
}

/// Like [`find_in`]; the flag says that the configured file or folder led to the mpv (not the search after it).
pub fn find_in_used(configured: &str, path_dirs: &[PathBuf], extra: &[PathBuf], windows: bool) -> Option<(PathBuf, bool)> {
    let c = configured.trim();
    if !c.is_empty() {
        let p = Path::new(c);
        if p.is_dir() {
            if let Some(f) = in_dir(p, windows) {
                return Some((f, true));
            }
        } else if windows && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("mpv.com")) {
            if let Some(f) = p.parent().and_then(|d| in_dir(d, true)) {
                return Some((f, true));
            }
        } else if is_program(p, windows) {
            return Some((p.to_path_buf(), true));
        }
    }
    for dir in path_dirs.iter().filter(|d| !d.as_os_str().is_empty()) {
        if let Some(f) = in_dir(dir, windows) {
            return Some((f, false));
        }
    }
    for e in extra {
        if e.is_dir() {
            if let Some(f) = in_dir(e, windows) {
                return Some((f, false));
            }
        } else if is_program(e, windows) {
            return Some((e.clone(), false));
        }
    }
    None
}

/// The program name in the output of `reg query ... /ve`: `    (Default)    REG_SZ    C:\...\mpv.exe`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_reg_query(text: &str) -> Option<PathBuf> {
    text.lines().find_map(|l| {
        let (_, rest) = l.split_once("REG_SZ").or_else(|| l.split_once("REG_EXPAND_SZ"))?;
        let v = rest.trim().trim_matches('"').trim();
        (!v.is_empty()).then(|| PathBuf::from(v))
    })
}

#[cfg(windows)]
fn registry_paths() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in ["HKCU", "HKLM"] {
        let key = format!(r"{root}\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\mpv.exe");
        let out = ffmpeg::command(Path::new("reg")).args(["query", &key, "/ve"]).stdout(Stdio::piped()).stderr(Stdio::null()).output();
        if let Some(p) = out.ok().filter(|o| o.status.success()).and_then(|o| parse_reg_query(&String::from_utf8_lossy(&o.stdout))) {
            found.push(p);
        }
    }
    found
}

#[cfg(not(windows))]
fn registry_paths() -> Vec<PathBuf> {
    Vec::new()
}

/// Looks for mpv the way the setting says (see [`find_in`]). Runs programs (`reg query`): not for the UI thread.
/// The flag says whether the configured location was the one used.
pub fn find(configured: &str) -> Option<(PathBuf, bool)> {
    let windows = cfg!(windows);
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    let mut extra = registry_paths();
    if !windows {
        extra.push(PathBuf::from("/Applications/mpv.app/Contents/MacOS/mpv"));
        extra.push(PathBuf::from("/opt/homebrew/bin"));
        extra.push(PathBuf::from("/usr/local/bin"));
        if let Some(home) = std::env::var_os("HOME") {
            extra.push(Path::new(&home).join(".local/bin"));
        }
    }
    find_in_used(configured, &path_dirs, &extra, windows)
}

// ------------------------------------------------------------------------------------------------ the protocol

/// What mpv says about a property or an event, the ones hdsync cares about.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Seek,
    PlaybackRestart,
    FileLoaded,
    EndFile,
    Pause(bool),
    /// `None`: no picture (yet).
    TimePos(Option<f64>),
    Speed(f64),
    Eof(bool),
    /// `options/video-sync`.
    VideoSync(String),
    /// `display-fps`; `None`: unknown (normal).
    DisplayFps(Option<f64>),
    Other(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    Reply { id: u64, error: String, data: Value },
    Event(Event),
}

/// One line of mpv's output; `None` for anything that is not a reply or an event.
pub fn parse_line(line: &str) -> Option<Msg> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    if let Some(name) = v["event"].as_str() {
        let data = &v["data"];
        let ev = match name {
            "seek" => Event::Seek,
            "playback-restart" => Event::PlaybackRestart,
            "file-loaded" => Event::FileLoaded,
            "end-file" => Event::EndFile,
            "property-change" => match v["name"].as_str()? {
                "time-pos" => Event::TimePos(data.as_f64()),
                "pause" => Event::Pause(data.as_bool()?),
                "speed" => Event::Speed(data.as_f64()?),
                "eof-reached" => Event::Eof(data.as_bool().unwrap_or(false)),
                "options/video-sync" => Event::VideoSync(data.as_str().unwrap_or("").to_owned()),
                "display-fps" => Event::DisplayFps(data.as_f64()),
                other => Event::Other(other.to_owned()),
            },
            other => Event::Other(other.to_owned()),
        };
        return Some(Msg::Event(ev));
    }
    let id = v["request_id"].as_u64()?;
    Some(Msg::Reply { id, error: v["error"].as_str().unwrap_or("").to_owned(), data: v["data"].clone() })
}

/// The line that sends `command` as request `id`.
pub fn request_line(id: u64, command: &[Value]) -> String {
    format!("{}\n", json!({ "command": command, "request_id": id }))
}

/// Splits a byte stream into lines (a line may arrive in pieces).
#[derive(Default)]
pub struct Lines {
    buf: Vec<u8>,
}

impl Lines {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let text = String::from_utf8_lossy(&line[..line.len() - 1]);
            if !text.trim().is_empty() {
                out.push(text.into_owned());
            }
        }
        out
    }
}

/// mpv's command line: `ipc` is the server name, the user's own settings stay in force.
pub fn mpv_args(ipc: &str, file: &Path, extra: &[String]) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec![
        format!("--input-ipc-server={ipc}").into(),
        "--pause".into(),
        "--mute=yes".into(),
        "--keep-open=yes".into(),
        "--force-window=yes".into(),
        "--hr-seek=yes".into(),
        "--save-position-on-quit=no".into(),
        "--no-resume-playback".into(),
        "--speed=1".into(),
        "--title=hdsync - mpv".into(),
    ];
    a.extend(extra.iter().map(OsString::from));
    a.push("--".into());
    a.push(file.into());
    a
}

/// The server name for this process's `n`th mpv.
pub fn ipc_name(n: u64) -> String {
    let id = format!("hdsync-{}-{n}", std::process::id());
    if cfg!(windows) { format!(r"\\.\pipe\{id}") } else { std::env::temp_dir().join(format!("{id}.sock")).to_string_lossy().into_owned() }
}

// ------------------------------------------------------------------------------------------------ time

/// mpv time of the picture shown at source time `s`: the grid time of the latest picture at or before it (the
/// first picture before the start). Exact picture times make the exact seek land on that picture.
pub fn picture_time(info: &VideoInfo, s: f64) -> f64 {
    let j = video::frame_index(info, s).unwrap_or(0);
    info.start - info.container_start + j as f64 / video::fps_f64(info)
}

/// mpv time that corresponds to source time `s` (not snapped to a picture).
pub fn mpv_of_source(info: &VideoInfo, s: f64) -> f64 {
    s + info.audio_start - info.container_start
}

/// Source time of mpv time `t`.
pub fn source_of_mpv(info: &VideoInfo, t: f64) -> f64 {
    t + info.container_start - info.audio_start
}

// ------------------------------------------------------------------------------------------------ transport

/// A connection to mpv.
pub trait Transport: Send {
    /// Waits up to `wait` for data. `Ok(0)`: nothing came. `Err`: the connection is gone.
    fn read_some(&mut self, buf: &mut [u8], wait: Duration) -> io::Result<usize>;
    fn write_all(&mut self, data: &[u8]) -> io::Result<()>;
}

#[cfg(unix)]
pub struct UnixTransport {
    stream: std::os::unix::net::UnixStream,
    timeout: Option<Duration>,
}

#[cfg(unix)]
impl UnixTransport {
    pub fn new(stream: std::os::unix::net::UnixStream) -> Self {
        Self { stream, timeout: None }
    }
}

#[cfg(unix)]
impl Transport for UnixTransport {
    fn read_some(&mut self, buf: &mut [u8], wait: Duration) -> io::Result<usize> {
        let wait = wait.max(Duration::from_millis(1));
        if self.timeout != Some(wait) {
            self.stream.set_read_timeout(Some(wait))?;
            self.timeout = Some(wait);
        }
        match self.stream.read(buf) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => Ok(n),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => Ok(0),
            Err(e) => Err(e),
        }
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.stream.write_all(data)
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn PeekNamedPipe(pipe: *mut core::ffi::c_void, buf: *mut core::ffi::c_void, size: u32, read: *mut u32, avail: *mut u32, left: *mut u32) -> i32;
}

/// A named pipe opened with `std::fs` (a synchronous handle): peeked before every read, so nothing blocks.
#[cfg(windows)]
pub struct PipeTransport {
    file: std::fs::File,
}

#[cfg(windows)]
impl Transport for PipeTransport {
    fn read_some(&mut self, buf: &mut [u8], wait: Duration) -> io::Result<usize> {
        use std::os::windows::io::AsRawHandle;
        let mut avail = 0u32;
        // SAFETY: the handle is valid while `self.file` lives; null pointers are allowed for the unused outputs.
        let ok = unsafe { PeekNamedPipe(self.file.as_raw_handle() as *mut _, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if avail == 0 {
            std::thread::sleep(wait);
            return Ok(0);
        }
        let n = (avail as usize).min(buf.len());
        match self.file.read(&mut buf[..n]) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            r => r,
        }
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.file.write_all(data)
    }
}

/// Connects to the server `name`, trying until `deadline` (mpv creates it a moment after it starts);
/// `gone` ends the wait early (the process exited).
fn connect(name: &str, deadline: Instant, gone: &mut dyn FnMut() -> bool) -> Result<Box<dyn Transport>, String> {
    let mut last = String::from("no try");
    while Instant::now() < deadline {
        #[cfg(unix)]
        let attempt = std::os::unix::net::UnixStream::connect(name).map(|s| Box::new(UnixTransport::new(s)) as Box<dyn Transport>);
        #[cfg(windows)]
        let attempt = std::fs::OpenOptions::new().read(true).write(true).open(name).map(|f| Box::new(PipeTransport { file: f }) as Box<dyn Transport>);
        match attempt {
            Ok(t) => return Ok(t),
            Err(e) => last = e.to_string(),
        }
        if gone() {
            return Err("mpv exited".into());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    Err(format!("cannot connect to mpv: {last}"))
}

// ------------------------------------------------------------------------------------------------ the IO thread

pub enum Kind {
    Connected,
    Msg(Msg),
    /// The connection or the process is gone (the reason, for the log).
    Closed(String),
}

pub struct Incoming {
    /// When the thread read it.
    pub at: Instant,
    pub kind: Kind,
}

enum Cmd {
    Send { due: Option<Instant>, line: String },
    /// Forget the commands that wait for their moment.
    CancelScheduled,
}

struct Shared {
    /// Poll every millisecond (playing) instead of every 10.
    fast: AtomicBool,
    shutdown: AtomicBool,
}

/// What the thread runs: the connection (made here, so a starting mpv can be waited for), the process and the
/// socket file to remove at the end.
struct Io {
    connect: Box<dyn FnOnce(&mut dyn FnMut() -> bool) -> Result<Box<dyn Transport>, String> + Send>,
    child: Option<Child>,
    cleanup: Option<PathBuf>,
    /// Ask mpv to quit when the client is closed (a second connection of the debug runs does not).
    quit: bool,
}

fn io_thread(io: Io, rx: Receiver<Cmd>, tx: Sender<Incoming>, shared: Arc<Shared>, wake: Arc<dyn Fn() + Send + Sync>) {
    let Io { connect, mut child, cleanup, quit } = io;
    let send = |at: Instant, kind: Kind, wake_up: bool| {
        let _ = tx.send(Incoming { at, kind });
        if wake_up {
            wake();
        }
    };
    let exited = |child: &mut Option<Child>| child.as_mut().is_some_and(|c| c.try_wait().map(|s| s.is_some()).unwrap_or(true));
    let mut reason = String::new();
    let mut transport = {
        let mut gone = || exited(&mut child) || shared.shutdown.load(Ordering::Acquire);
        connect(&mut gone)
    };
    match transport.as_mut() {
        Ok(t) if !shared.shutdown.load(Ordering::Acquire) => {
            let mut ok = true;
            for (id, name) in OBSERVED {
                let line = request_line(id, &[json!("observe_property"), json!(id), json!(name)]);
                ok &= t.write_all(line.as_bytes()).is_ok();
            }
            if ok {
                send(Instant::now(), Kind::Connected, true);
                reason = pump(t.as_mut(), &rx, &send, &shared, &mut child);
            } else {
                reason = "cannot write to mpv".into();
            }
        }
        Ok(_) => {}
        Err(e) => reason = e.clone(),
    }
    if quit && shared.shutdown.load(Ordering::Acquire) {
        if let Ok(t) = transport.as_mut() {
            let _ = t.write_all(request_line(0, &[json!("quit")]).as_bytes());
        }
    }
    // Wait for the process to go, kill it after the grace time (also when only the connection broke).
    if let Some(mut c) = child.take() {
        let until = Instant::now() + QUIT_GRACE;
        loop {
            match c.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) if Instant::now() >= until => {
                    let _ = c.kill();
                    let _ = c.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
    if let Some(p) = cleanup {
        let _ = std::fs::remove_file(p);
    }
    if !shared.shutdown.load(Ordering::Acquire) {
        send(Instant::now(), Kind::Closed(if reason.is_empty() { "mpv ended".into() } else { reason }), true);
    }
}

/// Writes and reads until the connection ends or the shutdown flag is set; gives the reason it ended.
fn pump(t: &mut dyn Transport, rx: &Receiver<Cmd>, send: &dyn Fn(Instant, Kind, bool), shared: &Shared, child: &mut Option<Child>) -> String {
    let mut lines = Lines::default();
    let mut buf = [0u8; 16384];
    let mut waiting: Vec<(Instant, String)> = Vec::new();
    let mut last_check = Instant::now();
    loop {
        while let Ok(c) = rx.try_recv() {
            match c {
                Cmd::Send { due: Some(d), line } if d > Instant::now() => waiting.push((d, line)),
                Cmd::Send { line, .. } => {
                    if t.write_all(line.as_bytes()).is_err() {
                        return "cannot write to mpv".into();
                    }
                }
                Cmd::CancelScheduled => waiting.clear(),
            }
        }
        let now = Instant::now();
        let mut i = 0;
        while i < waiting.len() {
            if waiting[i].0 <= now {
                let (_, line) = waiting.remove(i);
                if t.write_all(line.as_bytes()).is_err() {
                    return "cannot write to mpv".into();
                }
            } else {
                i += 1;
            }
        }
        if shared.shutdown.load(Ordering::Acquire) {
            return String::new();
        }
        let mut wait = Duration::from_millis(if shared.fast.load(Ordering::Relaxed) { 1 } else { 10 });
        if let Some(next) = waiting.iter().map(|w| w.0).min() {
            wait = wait.min(next.saturating_duration_since(now).max(Duration::from_micros(500)));
        }
        match t.read_some(&mut buf, wait) {
            Ok(0) => {}
            Ok(n) => {
                let at = Instant::now();
                for line in lines.push(&buf[..n]) {
                    if let Some(msg) = parse_line(&line) {
                        // The pictures' times (25 a second) are read from the clock of the messages; they do not wake the UI.
                        let wake_up = !matches!(msg, Msg::Event(Event::TimePos(_)));
                        send(at, Kind::Msg(msg), wake_up);
                    }
                }
            }
            Err(e) => return e.to_string(),
        }
        if last_check.elapsed() > Duration::from_millis(100) {
            last_check = Instant::now();
            if child.as_mut().is_some_and(|c| c.try_wait().map(|s| s.is_some()).unwrap_or(true)) {
                return "mpv exited".into();
            }
        }
    }
}

/// A running mpv (or a fake one in tests) and the way to talk to it.
pub struct Client {
    tx: Sender<Cmd>,
    rx: Receiver<Incoming>,
    shared: Arc<Shared>,
    next_id: u64,
    thread: Option<JoinHandle<()>>,
    /// Time 0 of the seconds the app counts.
    pub epoch: Instant,
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    name: String,
}

impl Client {
    /// Starts mpv with `file` (paused, see [`mpv_args`]) and connects to it in the background. `wake` is called
    /// when something arrives.
    pub fn start(program: &Path, file: &Path, wake: Arc<dyn Fn() + Send + Sync>) -> Result<Client, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let name = ipc_name(COUNTER.fetch_add(1, Ordering::Relaxed));
        #[allow(unused_mut)]
        let mut extra: Vec<String> = Vec::new();
        // Debug builds: extra arguments for the test runs (a virtual display needs --vo=x11, ...).
        #[cfg(debug_assertions)]
        if let Ok(v) = std::env::var("HDSYNC_DEBUG_MPV_ARGS") {
            extra.extend(v.split_whitespace().map(String::from));
        }
        let mut cmd = ffmpeg::command(program);
        cmd.args(mpv_args(&name, file, &extra)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // Linux: mpv ends with hdsync even when hdsync is killed (the quit is asked for otherwise).
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            unsafe extern "C" {
                fn prctl(option: i32, ...) -> i32;
            }
            // SAFETY: only prctl(PR_SET_PDEATHSIG, SIGTERM) runs between fork and exec; it is async-signal-safe.
            unsafe {
                cmd.pre_exec(|| {
                    prctl(1, 15);
                    Ok(())
                });
            }
        }
        let child = cmd.spawn().map_err(|e| trf!("cannot start mpv: {error}", error = e))?;
        let cleanup = (!cfg!(windows)).then(|| PathBuf::from(&name));
        let server = name.clone();
        let io = Io { connect: Box::new(move |gone| connect(&name, Instant::now() + CONNECT_TIMEOUT, gone)), child: Some(child), cleanup, quit: true };
        let mut client = Self::with_io(io, wake);
        client.name = server;
        Ok(client)
    }

    /// A client over a ready connection (tests).
    #[cfg(test)]
    fn over(t: Box<dyn Transport>, wake: Arc<dyn Fn() + Send + Sync>) -> Client {
        Self::with_io(Io { connect: Box::new(move |_| Ok(t)), child: None, cleanup: None, quit: true }, wake)
    }

    /// Debug runs: a second connection to the server `name` of a running mpv, which acts as the user. Closing it
    /// leaves mpv alone.
    #[cfg(debug_assertions)]
    pub fn attach(name: &str, wake: Arc<dyn Fn() + Send + Sync>) -> Client {
        let name = name.to_owned();
        let server = name.clone();
        let io = Io { connect: Box::new(move |gone| connect(&name, Instant::now() + CONNECT_TIMEOUT, gone)), child: None, cleanup: None, quit: false };
        let mut client = Self::with_io(io, wake);
        client.name = server;
        client
    }

    fn with_io(io: Io, wake: Arc<dyn Fn() + Send + Sync>) -> Client {
        let (tx, crx) = channel();
        let (itx, rx) = channel();
        let shared = Arc::new(Shared { fast: AtomicBool::new(false), shutdown: AtomicBool::new(false) });
        let s = shared.clone();
        let thread = std::thread::Builder::new().name("hdsync-mpv".into()).spawn(move || io_thread(io, crx, itx, s, wake)).ok();
        Client { tx, rx, shared, next_id: 100, thread, epoch: Instant::now(), name: String::new() }
    }

    /// The name of mpv's IPC server (the socket file or pipe).
    #[cfg(debug_assertions)]
    pub fn ipc_name(&self) -> &str {
        &self.name
    }

    /// Sends a command; returns its request id.
    pub fn send(&mut self, command: Vec<Value>) -> u64 {
        self.send_at(command, None)
    }

    /// Sends a command at the moment `due` (at once when it is `None` or past).
    pub fn send_at(&mut self, command: Vec<Value>, due: Option<Instant>) -> u64 {
        self.next_id += 1;
        let _ = self.tx.send(Cmd::Send { due, line: request_line(self.next_id, &command) });
        self.next_id
    }

    /// Drops the commands that wait for their moment.
    pub fn cancel_scheduled(&self) {
        let _ = self.tx.send(Cmd::CancelScheduled);
    }

    /// Fast polling (while playing) or idle polling.
    pub fn set_fast(&self, fast: bool) {
        self.shared.fast.store(fast, Ordering::Relaxed);
    }

    pub fn try_recv(&self) -> Option<Incoming> {
        self.rx.try_recv().ok()
    }

    /// Seconds from [`Client::epoch`] to `at`.
    pub fn secs(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.epoch).as_secs_f64()
    }

    /// Quits mpv and waits until it is gone (at most about a second after the quit).
    pub fn close(mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Client {
    /// Quits mpv in the background: the thread asks it to quit, kills it after a second and reaps it.
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
    }
}

// ------------------------------------------------------------------------------------------------ own and user

/// What the tracker found out.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Ask for `time-pos` (`note_query` with the request id; the reply comes to `on_msg`).
    QueryPos,
    /// An own seek arrived at this mpv time.
    OwnSeekDone(f64),
    /// An own seek got no answer or an error.
    OwnSeekLost,
    /// The user moved to this mpv time (seek, frame step, ...).
    UserSeek(f64),
    UserPause,
    /// The user started playing from this mpv time.
    UserPlay(f64),
    /// The user changed the speed: put the wanted one back.
    ResetSpeed,
    Loaded,
}

struct Own {
    /// Where it goes; `None`: a file load.
    target: Option<f64>,
    started: bool,
    sent: f64,
    id: Option<u64>,
}

/// Tells hdsync's own seeks, pauses and speed changes from the user's in mpv. Fed with the messages (time in
/// seconds) and told about every own command.
pub struct Tracker {
    frame: f64,
    loaded: bool,
    own_seek: Option<Own>,
    /// A seek that was not ours is under way.
    user_seek: bool,
    query: Option<u64>,
    query_at: f64,
    paused: Option<bool>,
    pause_expect: VecDeque<(bool, f64)>,
    unpause_at: Option<f64>,
    /// The picture mpv shows (mpv time), as far as it is known.
    last_pos: Option<f64>,
    last_seen: Option<f64>,
    /// hdsync's sound is the master (time-pos changes are playing, not the user's steps).
    playing: bool,
    speed_cur: f64,
    speed_wanted: f64,
    speed_sent: VecDeque<(f64, f64)>,
    eof_at: Option<f64>,
}

/// An unpause that is not followed by a pause within this long is "play" (a frame step toggles pause).
pub const STEP_WINDOW: f64 = 0.1;
/// Expected answers that do not come are forgotten after this long.
const EXPECT_TTL: f64 = 1.5;
/// While mpv plays, its position after an own seek may be this far past the target and still be ours.
const PLAYING_SLACK: f64 = 0.4;
/// An own seek without an answer is given up after this long.
const SEEK_TTL: f64 = 3.0;

impl Tracker {
    /// `frame`: the duration of a picture (differences below it are not a move).
    pub fn new(frame: f64) -> Self {
        Self {
            frame,
            loaded: false,
            own_seek: None,
            user_seek: false,
            query: None,
            query_at: 0.0,
            paused: None,
            pause_expect: VecDeque::new(),
            unpause_at: None,
            last_pos: None,
            last_seen: None,
            playing: false,
            speed_cur: 1.0,
            speed_wanted: 1.0,
            speed_sent: VecDeque::new(),
            eof_at: None,
        }
    }

    fn same(&self, a: f64, b: f64) -> bool {
        (a - b).abs() < self.frame * 0.9
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn last_pos(&self) -> Option<f64> {
        self.last_pos
    }

    pub fn paused(&self) -> Option<bool> {
        self.paused
    }

    /// An own pause or unpause is not confirmed by mpv yet.
    pub fn pause_pending(&self) -> bool {
        !self.pause_expect.is_empty()
    }

    /// An own seek (or load) is outstanding.
    pub fn own_pending(&self) -> bool {
        self.own_seek.is_some()
    }

    /// Anything is moving mpv's picture that is not playing: a seek (ours or not) or a position query.
    pub fn busy(&self) -> bool {
        self.own_seek.is_some() || self.user_seek || self.query.is_some()
    }

    /// What mpv shows is not known any more (it ran on its own).
    pub fn forget_pos(&mut self) {
        self.last_pos = None;
    }

    pub fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
    }

    /// hdsync sent a seek to mpv time `target` as request `id`.
    pub fn own_seek(&mut self, target: f64, id: u64, now: f64) {
        self.own_seek = Some(Own { target: Some(target), started: false, sent: now, id: Some(id) });
    }

    /// hdsync loads another file: nothing is known until it is loaded and its first picture is there.
    pub fn begin_load(&mut self, frame: f64, now: f64) {
        *self = Self { speed_wanted: self.speed_wanted, ..Self::new(frame) };
        self.own_seek = Some(Own { target: None, started: false, sent: now, id: None });
        self.paused = Some(true);
    }

    /// hdsync pauses or unpauses mpv. What mpv will say is expected (unless it is paused that way already, taking
    /// the commands that are not answered yet into account).
    pub fn own_pause(&mut self, paused: bool, now: f64) {
        let effective = self.pause_expect.back().map(|e| e.0).or(self.paused);
        if effective != Some(paused) {
            self.pause_expect.push_back((paused, now));
        }
    }

    pub fn own_speed(&mut self, speed: f64, now: f64) {
        self.speed_wanted = speed;
        let effective = self.speed_sent.back().map_or(self.speed_cur, |e| e.0);
        if (effective - speed).abs() > 1e-9 {
            self.speed_sent.push_back((speed, now));
        }
    }

    pub fn note_query(&mut self, id: u64) {
        self.query = Some(id);
    }


    pub fn on_msg(&mut self, now: f64, msg: &Msg) -> Vec<Action> {
        let mut out = Vec::new();
        match msg {
            Msg::Reply { id, error, data } => {
                if self.query == Some(*id) {
                    self.query = None;
                    let pos = data.as_f64().filter(|_| error == "success");
                    self.resolve(pos, &mut out);
                } else if self.own_seek.as_ref().is_some_and(|o| o.id == Some(*id)) && error != "success" {
                    self.own_seek = None;
                    out.push(Action::OwnSeekLost);
                }
            }
            Msg::Event(e) => self.on_event(now, e, &mut out),
        }
        out
    }

    fn on_event(&mut self, now: f64, e: &Event, out: &mut Vec<Action>) {
        self.expire(now);
        match e {
            Event::FileLoaded => {
                self.loaded = true;
                out.push(Action::Loaded);
            }
            Event::Seek => match self.own_seek.as_mut() {
                Some(o) if !o.started => o.started = true,
                _ => self.user_seek = true,
            },
            Event::PlaybackRestart => {
                if (self.own_seek.is_some() || self.user_seek) && self.query.is_none() {
                    out.push(Action::QueryPos);
                    // The query's id is set by `note_query`; until then the restart is waiting for it.
                    self.query = Some(0);
                    self.query_at = now;
                }
            }
            Event::TimePos(Some(p)) => {
                self.last_seen = Some(*p);
                if self.busy() {
                    return;
                }
                // While playing, and while an own pause or unpause is not confirmed yet (mpv shows a few more pictures
                // before it stops), the pictures are not the user's steps.
                if self.playing || !self.pause_expect.is_empty() {
                    self.last_pos = Some(*p);
                    return;
                }
                if self.unpause_at.is_some() {
                    return;
                }
                match self.last_pos {
                    None => self.last_pos = Some(*p),
                    Some(l) if !self.same(*p, l) => {
                        self.last_pos = Some(*p);
                        out.push(Action::UserSeek(*p));
                    }
                    _ => {}
                }
            }
            Event::TimePos(None) => {}
            Event::Pause(v) => self.on_pause(now, *v, out),
            Event::Speed(v) => {
                if let Some(i) = self.speed_sent.iter().position(|(s, _)| (s - v).abs() < 1e-6) {
                    self.speed_sent.drain(..=i);
                    self.speed_cur = *v;
                } else if (v - self.speed_wanted).abs() < 1e-6 {
                    self.speed_cur = *v;
                } else {
                    self.speed_cur = *v;
                    out.push(Action::ResetSpeed);
                }
            }
            Event::Eof(true) => self.eof_at = Some(now),
            Event::Eof(false) | Event::EndFile | Event::VideoSync(_) | Event::DisplayFps(_) | Event::Other(_) => {}
        }
    }

    fn on_pause(&mut self, now: f64, v: bool, out: &mut Vec<Action>) {
        if let Some(i) = self.pause_expect.iter().position(|(e, _)| *e == v) {
            self.pause_expect.drain(..=i);
            self.paused = Some(v);
            return;
        }
        let was = self.paused.replace(v);
        if was == Some(v) || was.is_none() {
            return;
        }
        if v {
            if self.unpause_at.take().is_some() {
                // A frame step: unpaused for one picture and paused again.
                if let Some(p) = self.last_seen.filter(|p| self.last_pos.is_none_or(|l| !self.same(*p, l))) {
                    self.last_pos = Some(p);
                    out.push(Action::UserSeek(p));
                }
            } else if self.eof_at.is_some_and(|t| (now - t).abs() < 1.0) {
                // mpv paused at the end of its file: not the user.
            } else {
                out.push(Action::UserPause);
            }
        } else {
            self.unpause_at = Some(now + STEP_WINDOW);
        }
    }

    /// The position of a finished seek (`None`: unknown).
    fn resolve(&mut self, pos: Option<f64>, out: &mut Vec<Action>) {
        let own = self.own_seek.take();
        let user = std::mem::take(&mut self.user_seek);
        let Some(pos) = pos.or(self.last_seen) else {
            if own.is_some() {
                out.push(Action::OwnSeekLost);
            }
            return;
        };
        let before = self.last_pos;
        self.last_pos = Some(pos);
        match own {
            Some(o) => match o.target {
                // While mpv runs it has moved on by the time its position is asked for (a few pictures).
                Some(t) if pos < t - 0.9 * self.frame || pos > t + if self.playing { PLAYING_SLACK } else { 0.9 * self.frame } => out.push(Action::UserSeek(pos)),
                _ => out.push(Action::OwnSeekDone(pos)),
            },
            None if user => {
                if self.playing || before.is_none_or(|b| !self.same(pos, b)) {
                    out.push(Action::UserSeek(pos));
                }
            }
            None => {}
        }
    }

    fn expire(&mut self, now: f64) {
        self.pause_expect.retain(|(_, t)| now - t < EXPECT_TTL);
        self.speed_sent.retain(|(_, t)| now - t < EXPECT_TTL);
    }

    /// Called regularly: timeouts, and the unpause that was not a frame step.
    pub fn tick(&mut self, now: f64) -> Vec<Action> {
        self.expire(now);
        let mut out = Vec::new();
        if self.own_seek.as_ref().is_some_and(|o| now - o.sent > SEEK_TTL) {
            self.own_seek = None;
            out.push(Action::OwnSeekLost);
        }
        if self.query.is_some() && now - self.query_at > SEEK_TTL {
            self.query = None;
            self.user_seek = false;
        }
        if let Some(t) = self.unpause_at {
            if now >= t && !self.busy() {
                self.unpause_at = None;
                if let Some(p) = self.last_pos.or(self.last_seen) {
                    out.push(Action::UserPlay(p));
                }
            }
        }
        out
    }

    /// Something that wants `tick` soon is pending.
    pub fn timers_pending(&self) -> bool {
        self.own_seek.is_some() || self.unpause_at.is_some() || self.query.is_some()
    }
}

// ------------------------------------------------------------------------------------------------ the clock

/// mpv's clock estimated from the moments `time-pos` changes. `time-pos` is the pts of the current picture, one
/// value per picture, set when the picture is queued (up to a picture early), so single values are not the
/// clock; every change is a point `(moment, pts)` of it. The speed is integrated so that speed changes do not
/// disturb the points, and the middle of the recent points is taken.
pub struct Clock {
    speed: f64,
    /// Integral of the speed at `last_w`.
    s_acc: f64,
    last_w: f64,
    points: VecDeque<f64>,
}

const CLOCK_POINTS: usize = 9;
const CLOCK_MIN: usize = 4;

impl Clock {
    pub fn new() -> Self {
        Self { speed: 1.0, s_acc: 0.0, last_w: 0.0, points: VecDeque::new() }
    }

    /// Forgets the points (after a seek); the speed stays.
    pub fn reset(&mut self) {
        self.points.clear();
    }

    fn integral(&self, w: f64) -> f64 {
        self.s_acc + self.speed * (w - self.last_w)
    }

    /// mpv runs at `speed` from moment `w` on.
    pub fn set_speed(&mut self, w: f64, speed: f64) {
        self.s_acc = self.integral(w);
        self.last_w = w;
        self.speed = speed;
    }

    /// `time-pos` changed to `pts` at moment `w`.
    pub fn note(&mut self, w: f64, pts: f64) {
        if self.points.len() == CLOCK_POINTS {
            self.points.pop_front();
        }
        self.points.push_back(pts - self.integral(w));
    }

    /// mpv time at moment `w`; `None` until there are enough points.
    pub fn at(&self, w: f64) -> Option<f64> {
        if self.points.len() < CLOCK_MIN {
            return None;
        }
        let mut v: Vec<f64> = self.points.iter().copied().collect();
        v.sort_by(|a, b| a.total_cmp(b));
        Some(v[v.len() / 2] + self.integral(w))
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

/// Below this error (seconds) nothing is done.
pub const CLOSE: f64 = 0.010;
/// A corrected error counts as gone below this.
const SETTLED: f64 = 0.003;
/// Above this error mpv is sought.
pub const SEEK_ABOVE: f64 = 0.250;
/// The first error after a jump of the position seeks above this.
pub const JUMP_SEEK_ABOVE: f64 = 0.080;
/// The speed stays within 1 +- this.
pub const MAX_SPEED_DELTA: f64 = 0.05;
/// Speed change per second of error.
const GAIN: f64 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ctl {
    Keep,
    Speed(f64),
    Seek,
}

/// Keeps mpv's clock on the sound's: errors (mpv minus heard, seconds) come about five times a second.
pub struct SyncControl {
    errs: VecDeque<f64>,
    correcting: bool,
    speed: f64,
    /// The error above which the first measurement after a jump seeks (the sound and mpv restart at different
    /// moments, so a larger gap than usual is not a drift but the jump's).
    first_limit: f64,
    pub seeks: u32,
    pub speed_changes: u32,
}

impl SyncControl {
    pub fn new() -> Self {
        Self { errs: VecDeque::new(), correcting: false, speed: 1.0, first_limit: SEEK_ABOVE, seeks: 0, speed_changes: 0 }
    }

    #[cfg(test)]
    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// After a seek or a restart: the errors measured before are no use. The speed goes back to 1.
    pub fn reset(&mut self) {
        self.errs.clear();
        self.correcting = false;
        self.speed = 1.0;
        self.first_limit = SEEK_ABOVE;
    }

    /// The errors measured so far are no use (a seek is under way); everything else stays.
    pub fn hold(&mut self) {
        self.errs.clear();
    }

    /// After a jump of both: the first measurement seeks above [`JUMP_SEEK_ABOVE`] instead of [`SEEK_ABOVE`].
    pub fn after_jump(&mut self) {
        self.reset();
        self.first_limit = JUMP_SEEK_ABOVE;
    }

    pub fn update(&mut self, err: f64) -> Ctl {
        if self.errs.len() == 3 {
            self.errs.pop_front();
        }
        self.errs.push_back(err);
        let mut v: Vec<f64> = self.errs.iter().copied().collect();
        v.sort_by(|a, b| a.total_cmp(b));
        // The middle of three; of two the smaller (a single odd value does not make a seek).
        let e = match v.len() {
            2 => if v[0].abs() < v[1].abs() { v[0] } else { v[1] },
            n => v[n / 2],
        };
        let limit = if self.errs.len() == 1 { std::mem::replace(&mut self.first_limit, SEEK_ABOVE) } else { SEEK_ABOVE };
        if e.abs() > limit {
            self.reset();
            self.seeks += 1;
            return Ctl::Seek;
        }
        if !self.correcting {
            if e.abs() <= CLOSE {
                return Ctl::Keep;
            }
            self.correcting = true;
        } else if e.abs() < SETTLED {
            self.correcting = false;
            if self.speed != 1.0 {
                self.speed = 1.0;
                self.speed_changes += 1;
                return Ctl::Speed(1.0);
            }
            return Ctl::Keep;
        }
        let want = ((1.0 - GAIN * e).clamp(1.0 - MAX_SPEED_DELTA, 1.0 + MAX_SPEED_DELTA) * 1000.0).round() / 1000.0;
        if (want - self.speed).abs() < 0.0015 {
            return Ctl::Keep;
        }
        self.speed = want;
        self.speed_changes += 1;
        Ctl::Speed(want)
    }
}

impl Default for SyncControl {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> VideoInfo {
        VideoInfo {
            stream_index: 0,
            codec: "h264".into(),
            width: 1920,
            height: 1080,
            sar: (1, 1),
            fps: (25, 1),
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

    // ------------------------------------------------------------------ protocol

    #[test]
    fn lines_are_split_across_partial_reads() {
        let mut l = Lines::default();
        assert!(l.push(b"{\"event\":\"se").is_empty());
        assert_eq!(l.push(b"ek\"}\n{\"event\":\"playback-restart\"}\n{\"ev"), ["{\"event\":\"seek\"}", "{\"event\":\"playback-restart\"}"]);
        assert_eq!(l.push(b"ent\":\"x\"}\r\n\n"), ["{\"event\":\"x\"}\r"]);
        // A multi byte character cut in two reads is whole in the line.
        let line = "{\"event\":\"x\u{e9}\"}\n".as_bytes();
        assert!(l.push(&line[..10]).is_empty());
        assert_eq!(l.push(&line[10..]), ["{\"event\":\"x\u{e9}\"}"]);
    }

    #[test]
    fn replies_and_events_parse() {
        assert_eq!(
            parse_line("{\"data\":12.5,\"request_id\":101,\"error\":\"success\"}"),
            Some(Msg::Reply { id: 101, error: "success".into(), data: json!(12.5) })
        );
        assert_eq!(
            parse_line("{\"error\":\"property unavailable\",\"request_id\":7}"),
            Some(Msg::Reply { id: 7, error: "property unavailable".into(), data: Value::Null })
        );
        assert_eq!(parse_line("{\"event\":\"seek\"}"), Some(Msg::Event(Event::Seek)));
        assert_eq!(parse_line("{\"event\":\"playback-restart\"}"), Some(Msg::Event(Event::PlaybackRestart)));
        assert_eq!(parse_line("{\"event\":\"property-change\",\"id\":1,\"name\":\"time-pos\",\"data\":0.04}"), Some(Msg::Event(Event::TimePos(Some(0.04)))));
        assert_eq!(parse_line("{\"event\":\"property-change\",\"id\":1,\"name\":\"time-pos\"}"), Some(Msg::Event(Event::TimePos(None))));
        assert_eq!(parse_line("{\"event\":\"property-change\",\"id\":2,\"name\":\"pause\",\"data\":true}"), Some(Msg::Event(Event::Pause(true))));
        assert_eq!(parse_line("{\"event\":\"property-change\",\"id\":3,\"name\":\"speed\",\"data\":1.02}"), Some(Msg::Event(Event::Speed(1.02))));
        assert_eq!(parse_line("{\"event\":\"tick\"}"), Some(Msg::Event(Event::Other("tick".into()))));
        assert_eq!(parse_line("not json"), None);
        assert_eq!(parse_line("{\"x\":1}"), None);
    }

    #[test]
    fn requests_are_one_json_line() {
        let l = request_line(5, &[json!("seek"), json!(1.5), json!("absolute+exact")]);
        assert!(l.ends_with('\n') && l.matches('\n').count() == 1);
        let v: Value = serde_json::from_str(&l).unwrap();
        assert_eq!(v["command"], json!(["seek", 1.5, "absolute+exact"]));
        assert_eq!(v["request_id"], 5);
    }

    #[test]
    fn command_line_overrides_only_what_it_must() {
        let a: Vec<String> = mpv_args("/tmp/s.sock", Path::new("/x/a b.mkv"), &["--vo=x11".into()]).iter().map(|s| s.to_string_lossy().into_owned()).collect();
        assert_eq!(a[0], "--input-ipc-server=/tmp/s.sock");
        for must in ["--pause", "--mute=yes", "--keep-open=yes", "--force-window=yes", "--hr-seek=yes", "--save-position-on-quit=no", "--no-resume-playback", "--speed=1", "--title=hdsync - mpv"] {
            assert!(a.iter().any(|x| x == must), "{must}");
        }
        // Nothing about volume, config or scripts.
        assert!(a.iter().all(|x| !x.contains("volume") && !x.contains("config") && !x.contains("script")));
        assert_eq!(a[a.len() - 2..], ["--", "/x/a b.mkv"]);
        assert!(a.iter().position(|x| x == "--vo=x11").unwrap() < a.len() - 2);
        let n = ipc_name(3);
        assert!(n.contains(&format!("hdsync-{}-3", std::process::id())));
        if cfg!(windows) {
            assert!(n.starts_with(r"\\.\pipe\hdsync-"));
        } else {
            assert!(n.ends_with(".sock"));
        }
    }

    // ------------------------------------------------------------------ time

    #[test]
    fn times_with_start_offsets() {
        let mut i = info();
        // Plain file: picture j at j / 25.
        assert!((picture_time(&i, 1.0) - 1.0).abs() < 1e-9);
        assert!((picture_time(&i, 1.019) - 1.0).abs() < 1e-9);
        assert!((picture_time(&i, 1.04) - 1.04).abs() < 1e-9);
        // Audio starts 0.5 s into the stream, the container at 0.1: mpv time = source + 0.4.
        i.audio_start = 0.5;
        i.container_start = 0.1;
        assert!((mpv_of_source(&i, 2.0) - 2.4).abs() < 1e-12);
        assert!((source_of_mpv(&i, 2.4) - 2.0).abs() < 1e-12);
        // The video starts at 0.3 in the stream: its picture j is at stream time 0.3 + j/25, mpv time 0.2 + j/25.
        i.start = 0.3;
        let s = 1.0; // stream time 1.5 = picture 30 (0.3 + 30/25 = 1.5)
        assert!((picture_time(&i, s) - (0.2 + 30.0 / 25.0)).abs() < 1e-9);
        // The picture's own source time maps back to its mpv time.
        let j = 30;
        let src = video::frame_source_time(&i, j);
        assert!((mpv_of_source(&i, src) - picture_time(&i, src)).abs() < 1e-9);
        // Before the first picture: the first picture.
        assert!((picture_time(&i, -5.0) - 0.2).abs() < 1e-9);
        // NTSC grid.
        let mut n = info();
        n.fps = (24000, 1001);
        assert!((picture_time(&n, 4.2) - 100.0 * 1001.0 / 24000.0).abs() < 1e-9);
    }

    // ------------------------------------------------------------------ path search

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hdsync-mpv-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(p: &Path) {
        std::fs::write(p, b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn search_order_and_forms() {
        let d = temp("search");
        let (a, b, c) = (d.join("a"), d.join("b"), d.join("c"));
        for x in [&a, &b, &c] {
            std::fs::create_dir_all(x).unwrap();
        }
        let name = mpv_name(cfg!(windows));
        touch(&b.join(name));
        touch(&c.join(name));
        let w = cfg!(windows);
        // PATH folders in order, then the extras.
        assert_eq!(find_in("", &[a.clone(), b.clone()], &[c.clone()], w), Some(b.join(name)));
        assert_eq!(find_in("", &[a.clone()], &[c.clone()], w), Some(c.join(name)));
        assert_eq!(find_in("", &[a.clone()], &[a.clone()], w), None);
        // An extra can be the file itself.
        assert_eq!(find_in("", &[], &[c.join(name)], w), Some(c.join(name)));
        // The setting wins: a file, or a folder.
        assert_eq!(find_in(c.join(name).to_str().unwrap(), &[b.clone()], &[], w), Some(c.join(name)));
        assert_eq!(find_in(c.to_str().unwrap(), &[b.clone()], &[], w), Some(c.join(name)));
        // A setting that leads nowhere: the rest is searched.
        assert_eq!(find_in(a.to_str().unwrap(), &[b.clone()], &[], w), Some(b.join(name)));
        assert_eq!(find_in("  ", &[b.clone()], &[], w), Some(b.join(name)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn windows_names_and_the_com_shim() {
        let d = temp("com");
        let (shim, real) = (d.join("shim"), d.join("real"));
        std::fs::create_dir_all(&shim).unwrap();
        std::fs::create_dir_all(&real).unwrap();
        // Only mpv.com in the PATH folder, which is a link to the install folder's mpv.com: the mpv.exe next to the target.
        touch(&real.join("mpv.com"));
        touch(&real.join("mpv.exe"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(real.join("mpv.com"), shim.join("mpv.com")).unwrap();
        #[cfg(not(unix))]
        touch(&shim.join("mpv.com"));
        let got = find_in("", &[shim.clone()], &[], true);
        #[cfg(unix)]
        assert_eq!(got.map(|p| std::fs::canonicalize(p).unwrap()), Some(std::fs::canonicalize(real.join("mpv.exe")).unwrap()));
        #[cfg(not(unix))]
        let _ = got;
        // mpv.exe itself in the folder wins over mpv.com.
        touch(&shim.join("mpv.exe"));
        assert_eq!(find_in("", &[shim.clone()], &[], true), Some(shim.join("mpv.exe")));
        // A configured mpv.com stands for the mpv.exe next to it.
        assert_eq!(find_in(shim.join("mpv.com").to_str().unwrap(), &[], &[], true), Some(shim.join("mpv.exe")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn says_whether_the_configured_one_was_used() {
        let d = temp("used");
        let (a, b) = (d.join("a"), d.join("b"));
        for x in [&a, &b] {
            std::fs::create_dir_all(x).unwrap();
        }
        let w = cfg!(windows);
        let name = mpv_name(w);
        touch(&a.join(name));
        touch(&b.join(name));
        assert_eq!(find_in_used(a.to_str().unwrap(), &[b.clone()], &[], w), Some((a.join(name), true)));
        assert_eq!(find_in_used(d.to_str().unwrap(), &[b.clone()], &[], w), Some((b.join(name), false)));
        assert_eq!(find_in_used("", &[b.clone()], &[], w), Some((b.join(name), false)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn files_that_cannot_run_are_not_mpv() {
        use std::os::unix::fs::PermissionsExt;
        let d = temp("noexec");
        let f = d.join("mpv");
        std::fs::write(&f, b"x").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(find_in("", &[d.clone()], &[], false), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn registry_answer() {
        let out = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\mpv.exe\r\n    (Default)    REG_SZ    C:\\Program Files\\mpv\\mpv.exe\r\n\r\n";
        assert_eq!(parse_reg_query(out), Some(PathBuf::from(r"C:\Program Files\mpv\mpv.exe")));
        assert_eq!(parse_reg_query("    (Default)    REG_SZ    \"D:\\m\\mpv.exe\"\r\n"), Some(PathBuf::from(r"D:\m\mpv.exe")));
        assert_eq!(parse_reg_query("ERROR: The system was unable to find the specified registry key or value."), None);
    }

    // ------------------------------------------------------------------ a scripted mpv

    /// A pretend mpv: what it says for the lines it gets, and what the "user" does in it.
    struct Fake {
        pos: f64,
        paused: bool,
        speed: f64,
        frame: f64,
    }

    impl Fake {
        fn new(frame: f64) -> Self {
            Fake { pos: 0.0, paused: true, speed: 1.0, frame }
        }

        fn ev(name: &str) -> String {
            format!("{{\"event\":\"{name}\"}}")
        }

        fn prop(name: &str, data: Value) -> String {
            json!({"event":"property-change","name":name,"data":data}).to_string()
        }

        /// The answer to one request line.
        fn handle(&mut self, line: &str) -> Vec<String> {
            let v: Value = serde_json::from_str(line).unwrap();
            let id = v["request_id"].clone();
            let cmd: Vec<Value> = v["command"].as_array().unwrap().clone();
            let reply = |data: Value| json!({"data": data, "request_id": id, "error": "success"}).to_string();
            match cmd[0].as_str().unwrap() {
                "seek" => {
                    self.pos = cmd[1].as_f64().unwrap();
                    vec![reply(Value::Null), Self::ev("seek"), Self::prop("time-pos", json!(self.pos)), Self::ev("playback-restart")]
                }
                "get_property" => vec![reply(json!(self.pos))],
                "set_property" => match cmd[1].as_str().unwrap() {
                    "pause" => {
                        let p = cmd[2].as_bool().unwrap();
                        let mut out = vec![reply(Value::Null)];
                        if p != self.paused {
                            self.paused = p;
                            out.push(Self::prop("pause", json!(p)));
                        }
                        out
                    }
                    "speed" => {
                        self.speed = cmd[2].as_f64().unwrap();
                        vec![reply(Value::Null), Self::prop("speed", json!(self.speed))]
                    }
                    _ => vec![reply(Value::Null)],
                },
                _ => vec![reply(Value::Null)],
            }
        }

        fn user_seek(&mut self, t: f64) -> Vec<String> {
            self.pos = t;
            vec![Self::ev("seek"), Self::prop("time-pos", json!(t)), Self::ev("playback-restart")]
        }

        fn user_step(&mut self) -> Vec<String> {
            self.pos += self.frame;
            vec![Self::prop("pause", json!(false)), Self::prop("time-pos", json!(self.pos)), Self::prop("pause", json!(true))]
        }

        fn user_back_step(&mut self) -> Vec<String> {
            self.pos -= self.frame;
            let mut v = vec![Self::prop("pause", json!(false))];
            v.extend(self.user_seek(self.pos));
            v.push(Self::prop("pause", json!(true)));
            v
        }

        fn user_pause(&mut self, p: bool) -> Vec<String> {
            self.paused = p;
            vec![Self::prop("pause", json!(p))]
        }
    }

    /// The tracker and the fake joined: own commands go to both, answers come back through `feed`.
    struct Rig {
        t: Tracker,
        fake: Fake,
        now: f64,
        actions: Vec<Action>,
        next_id: u64,
    }

    impl Rig {
        fn new() -> Self {
            let mut r = Rig { t: Tracker::new(0.04), fake: Fake::new(0.04), now: 0.0, actions: Vec::new(), next_id: 0 };
            // Start: the initial values and the first picture.
            r.t.begin_load(0.04, 0.0);
            r.feed(vec![Fake::prop("pause", json!(true)), Fake::prop("speed", json!(1.0)), Fake::ev("file-loaded"), Fake::prop("time-pos", json!(0.0)), Fake::ev("playback-restart")]);
            assert!(r.t.loaded());
            r.actions.clear();
            r
        }

        fn feed(&mut self, lines: Vec<String>) {
            self.now += 0.002;
            for l in lines {
                let Some(m) = parse_line(&l) else { continue };
                let acts = self.t.on_msg(self.now, &m);
                for a in acts {
                    self.take(a);
                }
            }
        }

        fn take(&mut self, a: Action) {
            if a == Action::QueryPos {
                // The app sends get_property and notes its id.
                self.next_id += 1;
                self.t.note_query(self.next_id);
                let reply = json!({"data": self.fake.pos, "request_id": self.next_id, "error": "success"}).to_string();
                self.actions.push(a);
                // The reply arrives with the next message batch.
                let acts = self.t.on_msg(self.now + 0.001, &parse_line(&reply).unwrap());
                for a in acts {
                    self.take(a);
                }
                return;
            }
            self.actions.push(a);
        }

        fn own_seek(&mut self, target: f64) {
            self.next_id += 1;
            let line = request_line(self.next_id, &[json!("seek"), json!(target), json!("absolute+exact")]);
            self.t.own_seek(target, self.next_id, self.now);
            let out = self.fake.handle(line.trim());
            self.feed(out);
        }

        fn own_pause(&mut self, p: bool) {
            self.t.own_pause(p, self.now);
            let line = request_line(1, &[json!("set_property"), json!("pause"), json!(p)]);
            let out = self.fake.handle(line.trim());
            self.feed(out);
        }

        fn own_speed(&mut self, s: f64) {
            self.t.own_speed(s, self.now);
            let line = request_line(1, &[json!("set_property"), json!("speed"), json!(s)]);
            let out = self.fake.handle(line.trim());
            self.feed(out);
        }

        fn wait(&mut self, secs: f64) {
            self.now += secs;
            let acts = self.t.tick(self.now);
            for a in acts {
                self.take(a);
            }
        }

        fn user(&mut self, lines: Vec<String>) {
            self.feed(lines);
        }

        fn drain(&mut self) -> Vec<Action> {
            std::mem::take(&mut self.actions).into_iter().filter(|a| *a != Action::QueryPos).collect()
        }
    }

    /// The places of the user's seeks (rounded to the millisecond).
    fn user_seeks(a: &[Action]) -> Vec<f64> {
        a.iter().filter_map(|x| if let Action::UserSeek(p) = x { Some((p * 1000.0).round() / 1000.0) } else { None }).collect()
    }

    #[test]
    fn own_seeks_are_not_the_users() {
        let mut r = Rig::new();
        r.own_seek(5.0);
        assert_eq!(r.drain(), [Action::OwnSeekDone(5.0)]);
        assert!(!r.t.own_pending());
        // Own pause and unpause, own speed.
        r.own_pause(false);
        r.wait(0.3);
        r.own_speed(1.03);
        r.own_speed(1.0);
        r.own_pause(true);
        r.wait(0.3);
        assert_eq!(r.drain(), []);
        // Own seeks again, one after the other, also to the same place.
        r.own_seek(6.0);
        r.own_seek(6.0);
        assert_eq!(r.drain(), [Action::OwnSeekDone(6.0), Action::OwnSeekDone(6.0)]);
    }

    #[test]
    fn the_users_seek_and_steps_while_stopped() {
        let mut r = Rig::new();
        r.own_seek(5.0);
        r.drain();
        // A seek by keys or mouse.
        let l = r.fake.user_seek(12.0);
        r.user(l);
        assert_eq!(user_seeks(&r.drain()), [12.0]);
        // A frame step forward: pause toggles briefly; no play, one move.
        let l = r.fake.user_step();
        r.user(l);
        r.wait(0.3);
        assert_eq!(user_seeks(&r.drain()), [12.04]);
        // A step back (a seek).
        let l = r.fake.user_back_step();
        r.user(l);
        r.wait(0.3);
        assert_eq!(user_seeks(&r.drain()), [12.0]);
        // A seek to the same picture is no move.
        let l = r.fake.user_seek(12.01);
        r.user(l);
        assert_eq!(r.drain(), []);
    }

    #[test]
    fn the_users_play_and_pause() {
        let mut r = Rig::new();
        r.own_seek(5.0);
        r.drain();
        // Unpaused for longer than a step: play from where it was.
        let l = r.fake.user_pause(false);
        r.user(l);
        r.wait(0.05);
        assert_eq!(r.drain(), []);
        r.wait(0.06);
        assert_eq!(r.drain(), [Action::UserPlay(5.0)]);
        // While hdsync plays, a pause in mpv is the user's.
        r.t.set_playing(true);
        r.own_pause(false);
        r.wait(0.5);
        assert_eq!(r.drain(), []);
        let l = r.fake.user_pause(true);
        r.user(l);
        assert_eq!(r.drain(), [Action::UserPause]);
    }

    #[test]
    fn a_seek_while_playing_is_the_users_and_ours_are_not() {
        let mut r = Rig::new();
        r.own_seek(5.0);
        r.drain();
        r.t.set_playing(true);
        r.own_pause(false);
        r.drain();
        // Time-pos running while playing: nothing.
        for k in 1..=10 {
            let p = 5.0 + 0.04 * k as f64;
            r.user(vec![Fake::prop("time-pos", json!(p))]);
        }
        assert_eq!(r.drain(), []);
        // The user seeks.
        let l = r.fake.user_seek(30.0);
        r.user(l);
        assert_eq!(user_seeks(&r.drain()), [30.0]);
        // An own resync seek.
        r.own_seek(31.0);
        assert_eq!(r.drain(), [Action::OwnSeekDone(31.0)]);
        // Playing: mpv has moved on a few pictures when its position is asked for after our seek.
        r.own_seek(35.0);
        r.drain();
        r.fake.pos = 35.0;
        r.t.own_seek(35.0, 77, r.now);
        r.fake.pos = 35.12;
        let l = vec![Fake::ev("seek"), Fake::ev("playback-restart")];
        r.user(l);
        assert_eq!(r.drain().len(), 1);
        // The user seeks while ours is under way: the place is not where we sent it.
        r.next_id += 1;
        r.t.own_seek(40.0, r.next_id, r.now);
        let l = r.fake.user_seek(50.0);
        r.user(l);
        assert_eq!(user_seeks(&r.drain()), [50.0]);
        assert!(!r.t.own_pending());
    }

    #[test]
    fn pictures_after_our_pause_but_before_its_confirmation_are_not_steps() {
        let mut r = Rig::new();
        r.own_seek(5.0);
        r.own_pause(false);
        r.t.set_playing(true);
        r.drain();
        // Playing stops: pause is asked for; mpv still shows two pictures before the pause takes effect.
        r.t.set_playing(false);
        r.t.own_pause(true, r.now);
        r.user(vec![Fake::prop("time-pos", json!(5.04)), Fake::prop("time-pos", json!(5.08)), Fake::prop("pause", json!(true))]);
        assert_eq!(r.drain(), []);
        // A step by the user afterwards is one.
        let l = r.fake.user_seek(9.0);
        r.user(l);
        assert_eq!(user_seeks(&r.drain()), [9.0]);
    }

    #[test]
    fn the_users_speed_is_put_back_and_the_end_of_the_file_is_not_a_pause() {
        let mut r = Rig::new();
        r.own_speed(1.02);
        assert_eq!(r.drain(), []);
        r.user(vec![Fake::prop("speed", json!(2.0))]);
        assert_eq!(r.drain(), [Action::ResetSpeed]);
        // At the end of the file mpv pauses by itself.
        r.t.set_playing(true);
        r.own_pause(false);
        r.drain();
        r.user(vec![Fake::prop("eof-reached", json!(true)), Fake::prop("pause", json!(true))]);
        assert_eq!(r.drain(), []);
    }

    #[test]
    fn lost_seeks_and_errors_are_given_up() {
        let mut r = Rig::new();
        r.next_id += 1;
        r.t.own_seek(5.0, r.next_id, r.now);
        r.wait(2.0);
        assert!(r.t.own_pending());
        r.wait(1.5);
        assert_eq!(r.drain(), [Action::OwnSeekLost]);
        // An error reply.
        r.next_id += 1;
        let id = r.next_id;
        r.t.own_seek(5.0, id, r.now);
        let acts = r.t.on_msg(r.now, &Msg::Reply { id, error: "property unavailable".into(), data: Value::Null });
        assert_eq!(acts, [Action::OwnSeekLost]);
        assert!(!r.t.own_pending());
    }

    #[cfg(unix)]
    #[test]
    fn a_client_talks_to_a_scripted_mpv_over_a_unix_socket() {
        use std::os::unix::net::UnixListener;
        let dir = temp("sock");
        let path = dir.join("m.sock");
        let listener = UnixListener::bind(&path).unwrap();
        // The fake: answers every request line, says seek events for seeks, and pauses by itself at the end.
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut fake = Fake::new(0.04);
            let mut lines = Lines::default();
            let mut buf = [0u8; 4096];
            // Write the first line in two pieces.
            s.write_all(b"{\"event\":\"file-").unwrap();
            std::thread::sleep(Duration::from_millis(20));
            s.write_all(b"loaded\"}\n").unwrap();
            loop {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    return;
                }
                for l in lines.push(&buf[..n]) {
                    let v: Value = serde_json::from_str(&l).unwrap();
                    if v["command"][0] == "quit" {
                        return;
                    }
                    if v["command"][0] == "observe_property" {
                        continue;
                    }
                    for out in fake.handle(&l) {
                        s.write_all(out.as_bytes()).unwrap();
                        s.write_all(b"\n").unwrap();
                    }
                }
            }
        });
        let stream = std::os::unix::net::UnixStream::connect(&path).unwrap();
        let woke = Arc::new(AtomicU64::new(0));
        let w = woke.clone();
        let mut client = Client::over(Box::new(UnixTransport::new(stream)), Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }));
        client.set_fast(true);
        let mut tracker = Tracker::new(0.04);
        tracker.begin_load(0.04, 0.0);
        let mut seen = Vec::new();
        // Takes in the messages until `done`; a restart is answered with the position query, as the app does.
        fn drive(client: &mut Client, tracker: &mut Tracker, seen: &mut Vec<Action>, done: &dyn Fn(&[Action]) -> bool) {
            let start = Instant::now();
            while !done(seen) {
                assert!(start.elapsed() < Duration::from_secs(5), "timeout, saw {seen:?}");
                match client.try_recv() {
                    Some(Incoming { at, kind: Kind::Msg(m) }) => {
                        for a in tracker.on_msg(client.secs(at), &m) {
                            if a == Action::QueryPos {
                                let q = client.send(vec![json!("get_property"), json!("time-pos")]);
                                tracker.note_query(q);
                            }
                            seen.push(a);
                        }
                    }
                    Some(_) => {}
                    None => std::thread::sleep(Duration::from_millis(1)),
                }
            }
        }
        // The first line came in two pieces.
        drive(&mut client, &mut tracker, &mut seen, &|s| s.contains(&Action::Loaded));
        let id = client.send(vec![json!("seek"), json!(7.0), json!("absolute+exact")]);
        tracker.own_seek(7.0, id, client.secs(Instant::now()));
        drive(&mut client, &mut tracker, &mut seen, &|s| s.contains(&Action::OwnSeekDone(7.0)));
        assert!(seen.contains(&Action::QueryPos));
        assert!(!seen.iter().any(|a| matches!(a, Action::UserSeek(_))));
        assert!(woke.load(Ordering::Relaxed) > 0);
        client.close();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_scheduled_command_waits_and_can_be_cancelled() {
        use std::os::unix::net::UnixListener;
        let dir = temp("sched");
        let path = dir.join("m.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = channel::<(Instant, String)>();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut lines = Lines::default();
            let mut buf = [0u8; 4096];
            loop {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    return;
                }
                for l in lines.push(&buf[..n]) {
                    let _ = tx.send((Instant::now(), l));
                }
            }
        });
        let stream = std::os::unix::net::UnixStream::connect(&path).unwrap();
        let mut client = Client::over(Box::new(UnixTransport::new(stream)), Arc::new(|| {}));
        client.set_fast(true);
        let t0 = Instant::now();
        client.send_at(vec![json!("set_property"), json!("pause"), json!(false)], Some(t0 + Duration::from_millis(80)));
        client.send_at(vec![json!("set_property"), json!("pause"), json!(true)], Some(t0 + Duration::from_millis(500)));
        std::thread::sleep(Duration::from_millis(150));
        client.cancel_scheduled();
        std::thread::sleep(Duration::from_millis(600));
        client.close();
        server.join().unwrap();
        let got: Vec<(Instant, String)> = rx.try_iter().filter(|(_, l)| l.contains("set_property")).collect();
        assert_eq!(got.len(), 1, "{got:?}");
        let late = got[0].0.duration_since(t0);
        assert!(late >= Duration::from_millis(75) && late < Duration::from_millis(120), "{late:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------------------------------------------------------------ clock and speed

    /// A simulated mpv: its position is `m0 + integral of speed * (1 + drift)`, the picture changes on a grid of
    /// `frame`, the moment of a change is seen with 1 ms resolution.
    struct Sim {
        w: f64,
        m: f64,
        speed: f64,
        drift: f64,
        frame: f64,
        shown: f64,
    }

    impl Sim {
        fn new(heard0: f64, offset: f64, drift: f64, frame: f64) -> Self {
            let m = heard0 + offset;
            Sim { w: 0.0, m, speed: 1.0, drift, frame, shown: (m / frame).floor() * frame }
        }

        /// One millisecond; the new picture's pts when it changed.
        fn step(&mut self) -> Option<f64> {
            self.w += 0.001;
            self.m += 0.001 * self.speed * (1.0 + self.drift);
            let p = (self.m / self.frame).floor() * self.frame;
            if p > self.shown + 1e-9 {
                self.shown = p;
                Some(p)
            } else {
                None
            }
        }
    }

    /// Runs the control against the simulation for `secs`; the heard time is the wall time.
    fn run_control(sim: &mut Sim, clock: &mut Clock, ctl: &mut SyncControl, secs: f64, errs: &mut Vec<f64>) {
        run_control_lead(sim, clock, ctl, secs, errs, 0.0)
    }

    /// As `run_control`, with the control taking `lead` off the clock (the time the picture is visible after `time-pos`).
    fn run_control_lead(sim: &mut Sim, clock: &mut Clock, ctl: &mut SyncControl, secs: f64, errs: &mut Vec<f64>, lead: f64) {
        let end = sim.w + secs;
        let mut next_check = sim.w + 0.2;
        while sim.w < end {
            if let Some(p) = sim.step() {
                clock.note(sim.w, p);
            }
            if sim.w >= next_check {
                next_check += 0.2;
                let Some(c) = clock.at(sim.w) else { continue };
                let err = c - lead - sim.w;
                errs.push(err);
                match ctl.update(err) {
                    Ctl::Speed(s) => {
                        sim.speed = s;
                        clock.set_speed(sim.w, s);
                    }
                    Ctl::Seek => {
                        // A seek lands at the sound's position (plus the 0.3 s it takes); here at once.
                        sim.m = sim.w;
                        sim.shown = (sim.m / sim.frame).floor() * sim.frame;
                        sim.speed = 1.0;
                        clock.set_speed(sim.w, 1.0);
                        clock.reset();
                    }
                    Ctl::Keep => {}
                }
            }
        }
    }

    #[test]
    fn the_clock_follows_frame_granular_time_pos() {
        let mut sim = Sim::new(0.0, 0.0, 0.0, 0.04);
        let mut c = Clock::new();
        assert_eq!(c.at(0.0), None);
        for _ in 0..1000 {
            if let Some(p) = sim.step() {
                c.note(sim.w, p);
            }
        }
        // The estimate is within a millisecond or two of the truth, between the changes too.
        let est = c.at(sim.w).unwrap();
        assert!((est - sim.m).abs() < 0.003, "{est} vs {}", sim.m);
        // With a speed change the points before it still count.
        c.set_speed(sim.w, 1.05);
        sim.speed = 1.05;
        for _ in 0..300 {
            if let Some(p) = sim.step() {
                c.note(sim.w, p);
            }
        }
        let est = c.at(sim.w).unwrap();
        assert!((est - sim.m).abs() < 0.004, "{est} vs {}", sim.m);
    }

    #[test]
    fn an_offset_of_80_ms_with_drift_is_corrected_without_jumps() {
        let mut sim = Sim::new(0.0, 0.080, 200e-6, 0.04);
        let (mut clock, mut ctl, mut errs) = (Clock::new(), SyncControl::new(), Vec::new());
        run_control(&mut sim, &mut clock, &mut ctl, 30.0, &mut errs);
        assert_eq!(ctl.seeks, 0);
        // After the first 10 s the real error stays under 10 ms.
        let late = sim.m - sim.w;
        assert!(late.abs() < 0.010, "{late}");
        assert!(errs.iter().skip(50).all(|e| e.abs() < 0.012), "{:?}", &errs[50..]);
        // The speed never left its band and is not changed all the time.
        assert!(sim.speed >= 0.95 && sim.speed <= 1.05);
        assert!(ctl.speed_changes < 40, "{}", ctl.speed_changes);
        // Drift alone (200 ppm = 12 ms a minute) keeps being followed for a long time.
        run_control(&mut sim, &mut clock, &mut ctl, 120.0, &mut errs);
        assert_eq!(ctl.seeks, 0);
        assert!((sim.m - sim.w).abs() < 0.012, "{}", sim.m - sim.w);
    }

    #[test]
    fn the_visible_picture_follows_the_sound_when_time_pos_comes_50_ms_early() {
        // The peer reports time-pos 50 ms before the picture is visible; the visible clock is `m - 0.05`.
        let mut sim = Sim::new(0.0, 0.080, 200e-6, 0.04);
        let (mut clock, mut ctl, mut errs) = (Clock::new(), SyncControl::new(), Vec::new());
        run_control_lead(&mut sim, &mut clock, &mut ctl, 30.0, &mut errs, display_lead("audio", None));
        assert_eq!(ctl.seeks, 0);
        let visible = sim.m - 0.050 - sim.w;
        assert!(visible.abs() < 0.012, "{visible}");
        assert!(errs.iter().skip(50).all(|e| e.abs() < 0.012), "{:?}", &errs[50..]);
    }

    #[test]
    fn the_display_lead_follows_the_video_sync_mode() {
        assert_eq!(display_lead("audio", None), 0.050);
        assert_eq!(display_lead("audio", Some(60.0)), 0.050);
        assert_eq!(display_lead("", None), 0.050);
        assert_eq!(display_lead("display-resample", None), 0.066);
        assert!((display_lead("display-resample", Some(60.0)) - 4.0 / 60.0).abs() < 1e-12);
        assert!((display_lead("display-vdrop", Some(144.0)) - 4.0 / 144.0).abs() < 1e-12);
        assert_eq!(display_lead("display-resample", Some(10.0)), 0.066);
        assert_eq!(display_lead("display-resample", Some(1000.0)), 0.066);
    }

    #[test]
    fn small_errors_change_nothing_and_large_ones_seek() {
        let mut ctl = SyncControl::new();
        for e in [0.004, -0.008, 0.009, 0.0, -0.005] {
            assert_eq!(ctl.update(e), Ctl::Keep);
        }
        // Above 10 ms the speed goes against the error (mpv ahead: slower), within 5 %.
        let mut ctl = SyncControl::new();
        assert_eq!(ctl.update(0.030), Ctl::Speed(0.985));
        assert_eq!(ctl.update(0.030), Ctl::Keep);
        let mut ctl = SyncControl::new();
        assert_eq!(ctl.update(-0.030), Ctl::Speed(1.015));
        // Never more than 5 %.
        let mut ctl = SyncControl::new();
        assert_eq!(ctl.update(0.2), Ctl::Speed(0.95));
        let mut ctl = SyncControl::new();
        assert_eq!(ctl.update(-0.2), Ctl::Speed(1.05));
        // Once it is gone the speed is 1 again.
        let mut ctl = SyncControl::new();
        for _ in 0..3 {
            ctl.update(0.02);
        }
        assert!(ctl.speed() < 1.0);
        let mut got = Ctl::Keep;
        for _ in 0..3 {
            got = ctl.update(0.001);
        }
        assert_eq!(got, Ctl::Keep);
        assert_eq!(ctl.speed(), 1.0);
        // More than 250 ms: seek (a single odd sample does not).
        let mut ctl = SyncControl::new();
        assert_eq!(ctl.update(0.001), Ctl::Keep);
        assert_eq!(ctl.update(0.4), Ctl::Keep);
        assert_eq!(ctl.update(0.4), Ctl::Seek);
        // A first value alone is believed.
        assert_eq!(SyncControl::new().update(-0.5), Ctl::Seek);
        assert_eq!(ctl.seeks, 1);
        assert_eq!(ctl.speed(), 1.0);
    }

    #[test]
    fn after_a_jump_the_first_gap_above_80_ms_seeks() {
        let mut ctl = SyncControl::new();
        ctl.after_jump();
        assert_eq!(ctl.update(0.15), Ctl::Seek);
        // Used once: the next first measurement is as usual.
        assert_eq!(ctl.update(0.15), Ctl::Speed(0.95));
        // `hold` keeps what a jump asked for and the speed; `reset` forgets it.
        let mut ctl = SyncControl::new();
        ctl.after_jump();
        ctl.hold();
        assert_eq!(ctl.update(0.15), Ctl::Seek);
        let mut ctl = SyncControl::new();
        ctl.after_jump();
        ctl.reset();
        assert_eq!(ctl.update(0.15), Ctl::Speed(0.95));
        let mut ctl = SyncControl::new();
        ctl.after_jump();
        assert_eq!(ctl.update(0.05), Ctl::Speed(0.975));
    }

    #[test]
    fn own_commands_that_are_not_answered_yet_are_still_expected() {
        let mut r = Rig::new();
        r.t.set_playing(true);
        // pause(true) was sent (mpv was running) and, before its answer, pause(false): both answers are ours.
        r.t.own_pause(false, r.now);
        r.drain();
        r.t.own_pause(true, r.now);
        r.t.own_pause(false, r.now);
        r.user(vec![Fake::prop("pause", json!(false)), Fake::prop("pause", json!(true)), Fake::prop("pause", json!(false))]);
        r.wait(0.5);
        assert_eq!(r.drain(), []);
    }

    #[test]
    fn a_large_start_error_is_fixed_by_a_seek() {
        let mut sim = Sim::new(0.0, 0.6, 0.0, 0.04);
        let (mut clock, mut ctl, mut errs) = (Clock::new(), SyncControl::new(), Vec::new());
        run_control(&mut sim, &mut clock, &mut ctl, 5.0, &mut errs);
        assert_eq!(ctl.seeks, 1);
        assert!((sim.m - sim.w).abs() < 0.012, "{}", sim.m - sim.w);
    }
}
