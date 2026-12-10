//! Audio sample sources: the whole file decoded upfront (16/32/48 kHz mono, cached in
//! the temp folder) or small pieces decoded on demand with ffmpeg.

use crate::ffmpeg::{self, AudioStream, Tools};
use crate::loudness::LoudnessMeter;
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

pub trait SampleSource: Send + Sync {
    /// Unique per source instance; used as a cache key.
    fn id(&self) -> u64;
    fn rate(&self) -> u32;
    /// Length in samples, exact once known, otherwise an estimate.
    fn len(&self) -> Option<i64>;
    /// Copies samples `start..start + out.len()` into `out`. Samples outside the
    /// file are zero. Returns `false` if part of the range is not decoded yet;
    /// the missing part has then been requested. With `wait` it blocks instead.
    fn read(&self, start: i64, out: &mut [f32], wait: bool) -> bool;
    /// Changes whenever new data arrives.
    fn version(&self) -> u64;
    /// Forgets requests that have not started yet (a new view replaces them).
    fn cancel_queued(&self) {}
    /// Short description for the status line.
    fn kind(&self) -> String;
    /// Peak as a fraction of full scale, once known (upfront decoding only).
    fn peak(&self) -> Option<f32> {
        None
    }
    /// Integrated loudness in LUFS, once measured (upfront decoding only).
    fn lufs(&self) -> Option<f32> {
        None
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Progress of an upfront decode.
pub struct Progress {
    pub done: AtomicU64,
    /// Expected total samples, if the duration is known.
    pub total: Option<u64>,
    pub finished: AtomicBool,
    pub cancel: AtomicBool,
    pub error: Mutex<Option<String>>,
    #[allow(dead_code)]
    pub from_cache: bool,
}

impl Progress {
    pub fn fraction(&self) -> Option<f32> {
        let total = self.total.filter(|t| *t > 0)?;
        Some((self.done.load(Ordering::Relaxed) as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }
}

// ---------------------------------------------------------------------------
// Upfront: mono at 16/32/48 kHz, readable while it is still decoding.

pub struct PcmSource {
    id: u64,
    rate: u32,
    data: RwLock<Vec<i16>>,
    pub progress: Arc<Progress>,
    version: AtomicU64,
    signal: (Mutex<()>, Condvar),
    /// Largest absolute sample seen so far, 0..=32768.
    peak: AtomicU32,
    peak_known: AtomicBool,
    /// Measures the loudness while samples arrive; `None` when it is already known from the cache.
    meter: Mutex<Option<LoudnessMeter>>,
    lufs: Mutex<Option<f32>>,
}

/// Largest absolute value of `samples` (-32768 counts as 32768).
fn chunk_peak(samples: &[i16]) -> u32 {
    samples.iter().map(|s| s.unsigned_abs() as u32).max().unwrap_or(0)
}

/// Parses the content of a `.peak` file: `peak=N` (0..=32768) and `lufs=X` lines. Unknown keys are ignored.
fn parse_peak_file(text: &str) -> (Option<u32>, Option<f32>) {
    let valid_peak = |t: &str| t.trim().parse::<u32>().ok().filter(|p| *p <= 32768);
    let (mut peak, mut lufs) = (None, None);
    for line in text.lines() {
        match line.split_once('=') {
            Some(("peak", v)) => peak = valid_peak(v),
            Some(("lufs", v)) => lufs = v.trim().parse::<f32>().ok().filter(|l| l.is_finite()),
            _ => {}
        }
    }
    (peak, lufs)
}

fn format_peak_file(peak: u32, lufs: Option<f32>) -> String {
    let mut text = format!("peak={peak}\n");
    if let Some(l) = lufs {
        text.push_str(&format!("lufs={l:.2}\n"));
    }
    text
}

fn peak_file(cache: &Path) -> PathBuf {
    cache.with_extension("peak")
}

impl PcmSource {
    fn write_peak(&self, cache: &Path) {
        let text = format_peak_file(self.peak.load(Ordering::Relaxed), *self.lufs.lock().unwrap());
        let _ = std::fs::write(peak_file(cache), text);
    }

    /// Stores the measured loudness; call once all samples have been pushed.
    fn finish_loudness(&self) {
        if let Some(meter) = self.meter.lock().unwrap().take() {
            *self.lufs.lock().unwrap() = meter.integrated();
        }
    }

    fn push(&self, samples: &[i16]) {
        self.peak.fetch_max(chunk_peak(samples), Ordering::Relaxed);
        if let Some(m) = self.meter.lock().unwrap().as_mut() {
            m.push(samples);
        }
        self.data.write().unwrap().extend_from_slice(samples);
        self.progress.done.fetch_add(samples.len() as u64, Ordering::Relaxed);
        self.version.fetch_add(1, Ordering::Release);
        self.signal.1.notify_all();
    }

    fn finish(&self, error: Option<String>) {
        if error.is_some() {
            *self.progress.error.lock().unwrap() = error;
        }
        self.progress.finished.store(true, Ordering::Release);
        self.version.fetch_add(1, Ordering::Release);
        self.signal.1.notify_all();
    }

    fn fill(&self, start: i64, out: &mut [f32]) -> bool {
        let data = self.data.read().unwrap();
        let avail = data.len() as i64;
        out.fill(0.0);
        let from = start.max(0);
        let to = (start + out.len() as i64).min(avail);
        for idx in from..to {
            out[(idx - start) as usize] = data[idx as usize] as f32 * (1.0 / 32768.0);
        }
        let end = start + out.len() as i64;
        end <= 0 || end <= avail || self.progress.is_finished()
    }
}

impl SampleSource for PcmSource {
    fn id(&self) -> u64 {
        self.id
    }
    fn rate(&self) -> u32 {
        self.rate
    }
    fn len(&self) -> Option<i64> {
        if self.progress.is_finished() {
            Some(self.data.read().unwrap().len() as i64)
        } else {
            self.progress.total.map(|t| t as i64)
        }
    }
    fn read(&self, start: i64, out: &mut [f32], wait: bool) -> bool {
        loop {
            if self.fill(start, out) || !wait {
                return self.fill(start, out);
            }
            let guard = self.signal.0.lock().unwrap();
            let _ = self.signal.1.wait_timeout(guard, Duration::from_millis(200)).unwrap();
        }
    }
    fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
    fn kind(&self) -> String {
        format!("{} kHz mono", self.rate / 1000)
    }
    fn peak(&self) -> Option<f32> {
        self.peak_known.load(Ordering::Acquire).then(|| self.peak.load(Ordering::Relaxed) as f32 / 32768.0)
    }
    fn lufs(&self) -> Option<f32> {
        if self.peak_known.load(Ordering::Acquire) { *self.lufs.lock().unwrap() } else { None }
    }
}

pub fn cache_dir() -> PathBuf {
    std::env::temp_dir().join("hdsync")
}

/// Before 0.9.0 (when the program was called pitchcompare) the cache lived in `<temp>/pitchcompare`.
/// Moves it to the new place, so the per-file volumes and the decoded audio carry over. Errors are ignored.
pub fn migrate_legacy_cache() {
    let new = cache_dir();
    let old = std::env::temp_dir().join("pitchcompare");
    if !new.exists() && old.is_dir() {
        let _ = std::fs::rename(old, new);
    }
}

/// Hasher seeded with what identifies the audio stream of a file (path, size, modified time, stream index).
fn file_hasher(path: &Path, stream: &AudioStream) -> std::collections::hash_map::DefaultHasher {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical.hash(&mut h);
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(&mut h);
        if let Ok(modified) = meta.modified() {
            modified.hash(&mut h);
        }
    }
    stream.audio_index.hash(&mut h);
    h
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().chars().filter(|c| c.is_alphanumeric() || "-_.".contains(*c)).take(40).collect())
        .unwrap_or_default()
}

fn cache_file(path: &Path, stream: &AudioStream, rate: u32) -> PathBuf {
    let mut h = file_hasher(path, stream);
    (rate, "s16le-mono-v1").hash(&mut h);
    cache_dir().join(format!("{}-{:016x}.s16", file_stem(path), h.finish()))
}

/// Per-file settings file in the cache folder; the same for every decode mode and rate.
pub fn settings_file(path: &Path, stream: &AudioStream) -> PathBuf {
    cache_dir().join(format!("{}-{:016x}.settings", file_stem(path), file_hasher(path, stream).finish()))
}

/// Settings remembered per audio file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FileSettings {
    /// Playback volume in dB (-24..=12).
    pub play_volume_db: f32,
}

impl Default for FileSettings {
    fn default() -> Self {
        Self { play_volume_db: 0.0 }
    }
}

/// Parses `key=value` lines. Unknown keys and invalid values are ignored.
fn parse_settings(text: &str) -> FileSettings {
    let mut s = FileSettings::default();
    for line in text.lines() {
        if let Some(("play_volume_db", v)) = line.split_once('=') {
            if let Some(db) = v.trim().parse::<f32>().ok().filter(|d| d.is_finite()) {
                s.play_volume_db = db.clamp(-24.0, 12.0);
            }
        }
    }
    s
}

fn format_settings(s: &FileSettings) -> String {
    format!("play_volume_db={}\n", s.play_volume_db)
}

impl FileSettings {
    pub fn load(path: &Path) -> Self {
        parse_settings(&std::fs::read_to_string(path).unwrap_or_default())
    }

    /// Errors are ignored (it is only a cache).
    pub fn save(&self, path: &Path) {
        let _ = std::fs::create_dir_all(cache_dir());
        let _ = std::fs::write(path, format_settings(self));
    }
}

fn le_to_i16(bytes: &[u8], out: &mut Vec<i16>) {
    out.clear();
    out.extend(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
}

/// Starts decoding (or loading the cached mixdown of) `path` in the background.
pub fn start_upfront(tools: &Tools, path: &Path, stream: &AudioStream, rate: u32, ctx: &egui::Context) -> Arc<PcmSource> {
    let cache = cache_file(path, stream, rate);
    let cached_len = std::fs::metadata(&cache).ok().map(|m| m.len() / 2).filter(|n| *n > 0);
    let total = cached_len.or_else(|| stream.duration.map(|d| (d * rate as f64).round() as u64));
    let source = Arc::new(PcmSource {
        id: next_id(),
        rate,
        data: RwLock::new(Vec::with_capacity(total.unwrap_or(0).min(1 << 31) as usize + 4096)),
        progress: Arc::new(Progress {
            done: AtomicU64::new(0),
            total,
            finished: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            error: Mutex::new(None),
            from_cache: cached_len.is_some(),
        }),
        version: AtomicU64::new(0),
        signal: (Mutex::new(()), Condvar::new()),
        peak: AtomicU32::new(0),
        peak_known: AtomicBool::new(false),
        meter: Mutex::new(Some(LoudnessMeter::new(rate))),
        lufs: Mutex::new(None),
    });
    if cached_len.is_some() {
        let text = std::fs::read_to_string(peak_file(&cache)).unwrap_or_default();
        if let (Some(p), Some(l)) = parse_peak_file(&text) {
            source.peak.store(p, Ordering::Relaxed);
            *source.lufs.lock().unwrap() = Some(l);
            *source.meter.lock().unwrap() = None;
            source.peak_known.store(true, Ordering::Release);
        }
    }
    let src = source.clone();
    let ctx = ctx.clone();
    let tools = tools.clone();
    let path = path.to_path_buf();
    let audio_index = stream.audio_index;
    std::thread::Builder::new()
        .name("upfront-decode".into())
        .spawn(move || {
            let result = if cached_len.is_some() {
                load_cache(&src, &cache, &ctx)
            } else {
                decode_upfront(&src, &tools, &path, audio_index, &cache, &ctx)
            };
            src.finish(result.err());
            ctx.request_repaint();
        })
        .expect("spawn decoder thread");
    source
}

fn load_cache(src: &PcmSource, cache: &Path, ctx: &egui::Context) -> Result<(), String> {
    let mut file = std::fs::File::open(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
    let mut buf = vec![0u8; 1 << 20];
    let mut samples = Vec::new();
    loop {
        if src.progress.cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            if !src.peak_known.load(Ordering::Acquire) {
                src.finish_loudness();
                src.peak_known.store(true, Ordering::Release);
                src.write_peak(cache);
            }
            return Ok(());
        }
        le_to_i16(&buf[..n & !1], &mut samples);
        src.push(&samples);
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

fn decode_upfront(
    src: &PcmSource,
    tools: &Tools,
    path: &Path,
    audio_index: usize,
    cache: &Path,
    ctx: &egui::Context,
) -> Result<(), String> {
    let mut child = ffmpeg::command(&tools.ffmpeg)
        .args(["-hide_banner", "-nostdin", "-v", "error", "-drc_scale", "0", "-i"])
        .arg(path)
        .args(["-map", &format!("0:a:{audio_index}"), "-vn", "-sn", "-dn"])
        .args(["-ac", "1", "-ar", &src.rate.to_string(), "-c:a", "pcm_s16le", "-f", "s16le", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run ffmpeg: {e}"))?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });

    let _ = std::fs::create_dir_all(cache_dir());
    let partial = cache.with_extension("partial");
    let mut out_file = std::fs::File::create(&partial).ok().map(std::io::BufWriter::new);

    let mut buf = vec![0u8; 1 << 16];
    let mut carry: Option<u8> = None;
    let mut bytes = Vec::with_capacity(buf.len() + 1);
    let mut samples = Vec::new();
    loop {
        if src.progress.cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            drop(out_file);
            let _ = std::fs::remove_file(&partial);
            return Err("cancelled".into());
        }
        let n = match stdout.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        };
        bytes.clear();
        bytes.extend(carry.take());
        bytes.extend_from_slice(&buf[..n]);
        if bytes.len() % 2 == 1 {
            carry = bytes.pop();
        }
        if let Some(f) = out_file.as_mut() {
            if f.write_all(&bytes).is_err() {
                out_file = None;
            }
        }
        le_to_i16(&bytes, &mut samples);
        src.push(&samples);
        ctx.request_repaint_after(Duration::from_millis(150));
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let errors = err_reader.join().unwrap_or_default();
    let decoded = src.progress.done.load(Ordering::Relaxed);
    if !status.success() && decoded == 0 {
        let _ = std::fs::remove_file(&partial);
        let last = errors.lines().last().unwrap_or("ffmpeg failed").to_owned();
        return Err(last);
    }
    match out_file.map(|f| f.into_inner()) {
        Some(Ok(file)) if status.success() => {
            drop(file);
            if std::fs::rename(&partial, cache).is_ok() {
                src.finish_loudness();
                src.write_peak(cache);
            }
        }
        _ => {
            let _ = std::fs::remove_file(&partial);
        }
    }
    src.finish_loudness();
    src.peak_known.store(true, Ordering::Release);
    Ok(())
}

// ---------------------------------------------------------------------------
// On demand: chunks decoded by ffmpeg when a view needs them.

const CHUNK: i64 = 1 << 15;
const MAX_CHUNKS: usize = 2048;
const WORKERS: usize = 4;

struct OdState {
    chunks: HashMap<i64, (Arc<[f32]>, u64)>,
    queue: Vec<i64>,
    queued: HashSet<i64>,
    inflight: HashSet<i64>,
    tick: u64,
    shutdown: bool,
    eof: Option<i64>,
    error: Option<String>,
}

struct OdShared {
    state: Mutex<OdState>,
    cond: Condvar,
    version: AtomicU64,
    ffmpeg: PathBuf,
    path: PathBuf,
    audio_index: usize,
    rate: u32,
    ctx: egui::Context,
}

pub struct OnDemandSource {
    id: u64,
    shared: Arc<OdShared>,
    estimate: Option<i64>,
}

impl OnDemandSource {
    pub fn new(tools: &Tools, path: &Path, stream: &AudioStream, ctx: &egui::Context) -> Arc<Self> {
        let shared = Arc::new(OdShared {
            state: Mutex::new(OdState {
                chunks: HashMap::new(),
                queue: Vec::new(),
                queued: HashSet::new(),
                inflight: HashSet::new(),
                tick: 0,
                shutdown: false,
                eof: None,
                error: None,
            }),
            cond: Condvar::new(),
            version: AtomicU64::new(0),
            ffmpeg: tools.ffmpeg.clone(),
            path: path.to_path_buf(),
            audio_index: stream.audio_index,
            rate: stream.sample_rate.max(1),
            ctx: ctx.clone(),
        });
        for i in 0..WORKERS {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name(format!("ondemand-{i}"))
                .spawn(move || worker(&shared))
                .expect("spawn decoder thread");
        }
        let estimate = stream.duration.map(|d| (d * stream.sample_rate as f64).round() as i64);
        Arc::new(Self { id: next_id(), shared, estimate })
    }

    pub fn error(&self) -> Option<String> {
        self.shared.state.lock().unwrap().error.clone()
    }

    /// Copies what is available; returns the chunks that are missing.
    fn copy(&self, st: &mut OdState, start: i64, out: &mut [f32]) -> Vec<i64> {
        out.fill(0.0);
        let end = start + out.len() as i64;
        let from = start.max(0);
        let to = st.eof.map_or(end, |e| end.min(e));
        let mut missing = Vec::new();
        if from >= to {
            return missing;
        }
        st.tick += 1;
        let tick = st.tick;
        for k in from / CHUNK..=(to - 1) / CHUNK {
            match st.chunks.get_mut(&k) {
                Some((data, used)) => {
                    *used = tick;
                    let c0 = k * CHUNK;
                    let a = from.max(c0);
                    let b = to.min(c0 + CHUNK);
                    for idx in a..b {
                        out[(idx - start) as usize] = data[(idx - c0) as usize];
                    }
                }
                None => missing.push(k),
            }
        }
        missing
    }

    fn request(&self, st: &mut OdState, missing: &[i64]) {
        let mut added = false;
        for &k in missing {
            if !st.queued.contains(&k) && !st.inflight.contains(&k) {
                st.queue.push(k);
                st.queued.insert(k);
                added = true;
            }
        }
        if added {
            self.shared.cond.notify_all();
        }
    }
}

impl Drop for OnDemandSource {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().shutdown = true;
        self.shared.cond.notify_all();
    }
}

impl SampleSource for OnDemandSource {
    fn id(&self) -> u64 {
        self.id
    }
    fn rate(&self) -> u32 {
        self.shared.rate
    }
    fn len(&self) -> Option<i64> {
        self.shared.state.lock().unwrap().eof.or(self.estimate)
    }
    fn read(&self, start: i64, out: &mut [f32], wait: bool) -> bool {
        let mut st = self.shared.state.lock().unwrap();
        loop {
            let missing = self.copy(&mut st, start, out);
            if missing.is_empty() {
                return true;
            }
            self.request(&mut st, &missing);
            if !wait || st.shutdown {
                return false;
            }
            st = self.shared.cond.wait_timeout(st, Duration::from_millis(250)).unwrap().0;
        }
    }
    fn version(&self) -> u64 {
        self.shared.version.load(Ordering::Acquire)
    }
    fn cancel_queued(&self) {
        let mut st = self.shared.state.lock().unwrap();
        st.queue.clear();
        st.queued.clear();
    }
    fn kind(&self) -> String {
        format!("{} Hz on demand", self.shared.rate)
    }
}

fn worker(shared: &OdShared) {
    loop {
        let k = {
            let mut st = shared.state.lock().unwrap();
            loop {
                if st.shutdown {
                    return;
                }
                if let Some(k) = st.queue.pop() {
                    st.queued.remove(&k);
                    st.inflight.insert(k);
                    break k;
                }
                st = shared.cond.wait(st).unwrap();
            }
        };
        let (data, got, err) = decode_chunk(shared, k);
        let mut st = shared.state.lock().unwrap();
        st.inflight.remove(&k);
        if let Some(e) = err {
            st.error = Some(e);
        }
        if got < CHUNK as usize {
            let end = k * CHUNK + got as i64;
            st.eof = Some(st.eof.map_or(end, |e: i64| e.min(end)));
        }
        st.tick += 1;
        let tick = st.tick;
        st.chunks.insert(k, (data.into(), tick));
        if st.chunks.len() > MAX_CHUNKS {
            let mut by_age: Vec<(u64, i64)> = st.chunks.iter().map(|(k, (_, t))| (*t, *k)).collect();
            by_age.sort_unstable();
            for (_, old) in by_age.into_iter().take(MAX_CHUNKS / 4) {
                st.chunks.remove(&old);
            }
        }
        drop(st);
        shared.version.fetch_add(1, Ordering::Release);
        shared.cond.notify_all();
        shared.ctx.request_repaint();
    }
}

fn decode_chunk(shared: &OdShared, k: i64) -> (Vec<f32>, usize, Option<String>) {
    let rate = shared.rate as f64;
    let start = (k * CHUNK) as f64 / rate;
    let dur = (CHUNK + 4096) as f64 / rate;
    let output = ffmpeg::command(&shared.ffmpeg)
        .args(["-hide_banner", "-nostdin", "-v", "error", "-drc_scale", "0", "-ss", &format!("{start:.6}"), "-i"])
        .arg(&shared.path)
        .args(["-map", &format!("0:a:{}", shared.audio_index), "-vn", "-sn", "-dn"])
        .args(["-t", &format!("{dur:.6}"), "-ac", "1", "-ar", &shared.rate.to_string()])
        .args(["-c:a", "pcm_f32le", "-f", "f32le", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let mut data = vec![0f32; CHUNK as usize];
    match output {
        Ok(out) => {
            let got = (out.stdout.len() / 4).min(CHUNK as usize);
            for (i, b) in out.stdout.chunks_exact(4).take(got).enumerate() {
                data[i] = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
            let err = (!out.status.success()).then(|| {
                String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("ffmpeg failed").to_owned()
            });
            (data, got, err)
        }
        Err(e) => (data, CHUNK as usize, Some(format!("cannot run ffmpeg: {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_peak_uses_unsigned_abs() {
        assert_eq!(chunk_peak(&[]), 0);
        assert_eq!(chunk_peak(&[i16::MIN]), 32768);
        assert_eq!(chunk_peak(&[-5, 3]), 5);
        assert_eq!(chunk_peak(&[-5, 7, 3]), 7);
    }

    #[test]
    fn settings_text() {
        assert_eq!(parse_settings("play_volume_db=-3\n").play_volume_db, -3.0);
        assert_eq!(parse_settings("x=1\nplay_volume_db=99").play_volume_db, 12.0);
        assert_eq!(parse_settings("play_volume_db=-99").play_volume_db, -24.0);
        assert_eq!(parse_settings("play_volume_db=abc").play_volume_db, 0.0);
        assert_eq!(parse_settings("play_volume_db=NaN").play_volume_db, 0.0);
        assert_eq!(parse_settings("abc"), FileSettings::default());
        assert_eq!(format_settings(&FileSettings { play_volume_db: -3.0 }), "play_volume_db=-3\n");
        assert_eq!(parse_settings(&format_settings(&FileSettings { play_volume_db: 2.5 })).play_volume_db, 2.5);
    }

    #[test]
    fn chunk_peak_file_text() {
        assert_eq!(parse_peak_file("peak=28127\nlufs=-23.41\n"), (Some(28127), Some(-23.41)));
        assert_eq!(parse_peak_file("peak=32768\n"), (Some(32768), None));
        assert_eq!(parse_peak_file("lufs=-20.5\nother=1\npeak=5"), (Some(5), Some(-20.5)));
        assert_eq!(parse_peak_file("peak=32769\n"), (None, None));
        assert_eq!(parse_peak_file("lufs=abc"), (None, None));
        assert_eq!(parse_peak_file("abc"), (None, None));
        assert_eq!(format_peak_file(28127, Some(-23.4149)), "peak=28127\nlufs=-23.41\n");
        assert_eq!(format_peak_file(7, None), "peak=7\n");
        assert_eq!(peak_file(Path::new("/x/a-1.s16")), Path::new("/x/a-1.peak"));
    }
}
