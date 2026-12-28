//! Audio sample source: the whole file decoded upfront (mono, at the file's own sample
//! rate, cached as a mono 16-bit WAV in the temp folder).

use crate::export::{self, FillDownmix};
use crate::ffmpeg::{self, AudioStream, Tools};
use crate::i18n::{tr, trf};
use eframe::egui;
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

pub trait SampleSource: Send + Sync {
    /// Unique per source instance; used as a cache key.
    fn id(&self) -> u64;
    fn rate(&self) -> u32;
    /// Length in samples, exact once known, otherwise an estimate.
    fn len(&self) -> Option<i64>;
    /// Samples decoded so far: `read` is complete for every range that ends at or before this.
    fn available(&self) -> i64 {
        self.len().unwrap_or(0)
    }
    /// Copies samples `start..start + out.len()` into `out`. Samples outside the
    /// file are zero. Returns `false` if part of the range is not decoded yet;
    /// the missing part has then been requested. With `wait` it blocks instead.
    fn read(&self, start: i64, out: &mut [f32], wait: bool) -> bool;
    /// Changes whenever new data arrives.
    fn version(&self) -> u64;
    /// Forgets requests that have not started yet (a new view replaces them).
    fn cancel_queued(&self) {}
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
// Upfront: mono at the file's sample rate, readable while it is still decoding.

pub struct PcmSource {
    id: u64,
    rate: u32,
    data: RwLock<Vec<i16>>,
    pub progress: Arc<Progress>,
    version: AtomicU64,
    signal: (Mutex<()>, Condvar),
}

impl PcmSource {
    /// An empty source that decodes nothing (a track waiting for a choice): no samples, reads give silence at once.
    pub fn placeholder(stream: &AudioStream) -> Arc<PcmSource> {
        let rate = if stream.sample_rate == 0 { 48_000 } else { stream.sample_rate };
        Arc::new(PcmSource {
            id: next_id(),
            rate,
            data: RwLock::new(Vec::new()),
            progress: Arc::new(Progress {
                done: AtomicU64::new(0),
                total: Some(0),
                finished: AtomicBool::new(true),
                cancel: AtomicBool::new(false),
                error: Mutex::new(None),
                from_cache: false,
            }),
            version: AtomicU64::new(0),
            signal: (Mutex::new(()), Condvar::new()),
        })
    }

    fn push(&self, samples: &[i16]) {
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
    fn available(&self) -> i64 {
        self.data.read().unwrap().len() as i64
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
}

pub fn cache_dir() -> PathBuf {
    std::env::temp_dir().join("hdsync")
}

/// Sum of the file sizes in `dir`, recursing into subfolders. A missing folder counts as 0.
pub fn dir_size(dir: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Binary-unit size label: `512 B`, `1.50 KiB`, `12.34 MiB`, `8.89 GiB`, `1.20 TiB`.
pub fn bytes_label(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.2} {}", UNITS[i])
}

/// What identifies a file for the cache name: canonical path, length and modified time. Taken once when the
/// file is opened (on a background thread: it touches the disk) and kept with the track.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    canonical: PathBuf,
    len: Option<u64>,
    modified: Option<std::time::SystemTime>,
}

impl FileId {
    pub fn of(path: &Path) -> Self {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let meta = std::fs::metadata(path).ok();
        Self { canonical, len: meta.as_ref().map(|m| m.len()), modified: meta.and_then(|m| m.modified().ok()) }
    }
}

/// Hasher seeded with what identifies the audio stream of a file (path, size, modified time, stream index).
fn file_hasher(id: &FileId, stream: &AudioStream) -> std::collections::hash_map::DefaultHasher {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    id.canonical.hash(&mut h);
    if let Some(len) = id.len {
        len.hash(&mut h);
        if let Some(modified) = id.modified {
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

/// What the original is decoded to before the mono mixdown, so that it has the second track's channels
/// (the same conversion the export uses for the gaps filled from the original).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MatchTo {
    pub channels: u32,
    /// The second track's channel layout, empty if unknown.
    pub layout: String,
    pub downmix: FillDownmix,
}

impl MatchTo {
    /// For labels: `\u{2192} stereo (ffmpeg downmix)`, `\u{2192} 5.1 (ffmpeg upmix)`.
    pub fn describe(&self, from: &AudioStream) -> String {
        let how = match self.downmix {
            FillDownmix::Ffmpeg => "ffmpeg",
            FillDownmix::Dolby => "Dolby",
        };
        let layout = crate::ffmpeg::layout_label(&self.layout, self.channels);
        if self.channels > from.channels {
            trf!("\u{2192} {layout} ({how} upmix)", layout, how)
        } else {
            trf!("\u{2192} {layout} ({how} downmix)", layout, how)
        }
    }
}

fn cache_file(path: &Path, id: &FileId, stream: &AudioStream, rate: u32, matched: Option<&MatchTo>) -> PathBuf {
    let mut h = file_hasher(id, stream);
    match matched {
        None => (rate, "s16le-mono-v1").hash(&mut h),
        Some(m) => (rate, "matched-v1", m).hash(&mut h),
    }
    cache_dir().join(format!("{}-{:016x}.wav", file_stem(path), h.finish()))
}

/// Largest data chunk a canonical 44-byte-header WAV can hold.
const WAV_MAX_DATA: u64 = u32::MAX as u64 - 36;

/// Canonical 44-byte header of a mono 16-bit PCM WAV with `data_len` bytes of samples.
fn wav_header(rate: u32, data_len: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data_len).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&1u16.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_len.to_le_bytes());
    h
}

/// Validates a WAV (RIFF/WAVE, PCM 16-bit mono at `rate`) and returns the byte offset and byte length of its
/// data chunk. `file_len` is the whole file's length; a data chunk that runs past it is rejected.
fn parse_wav<R: Read + Seek>(r: &mut R, rate: u32, file_len: u64) -> Option<(u64, u64)> {
    let mut h = [0u8; 12];
    r.read_exact(&mut h).ok()?;
    if &h[0..4] != b"RIFF" || &h[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12u64;
    let mut fmt_ok = false;
    loop {
        let mut c = [0u8; 8];
        r.read_exact(&mut c).ok()?;
        let size = u32::from_le_bytes([c[4], c[5], c[6], c[7]]) as u64;
        let body = pos + 8;
        match &c[0..4] {
            b"fmt " => {
                if size < 16 {
                    return None;
                }
                let mut f = [0u8; 16];
                r.read_exact(&mut f).ok()?;
                let u16_at = |i: usize| u16::from_le_bytes([f[i], f[i + 1]]);
                let u32_at = |i: usize| u32::from_le_bytes([f[i], f[i + 1], f[i + 2], f[i + 3]]);
                fmt_ok = u16_at(0) == 1 && u16_at(2) == 1 && u32_at(4) == rate && u16_at(14) == 16;
                if !fmt_ok {
                    return None;
                }
            }
            b"data" => {
                if !fmt_ok || body + size > file_len {
                    return None;
                }
                return Some((body, size));
            }
            _ => {}
        }
        pos = body + size + (size & 1);
        if pos >= file_len {
            return None;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
    }
}

/// Byte offset and sample count of the usable cache file, or `None` (missing or invalid: decode again).
fn cache_info(cache: &Path, rate: u32) -> Option<(u64, u64)> {
    let mut f = std::fs::File::open(cache).ok()?;
    let len = f.metadata().ok()?.len();
    let (off, bytes) = parse_wav(&mut f, rate, len)?;
    (bytes >= 2).then_some((off, bytes / 2))
}

fn le_to_i16(bytes: &[u8], out: &mut Vec<i16>) {
    out.clear();
    out.extend(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
}

/// Like `start_upfront_id`, taking the file's identity from the disk now.
#[cfg(test)]
mod bytes_label_tests {
    use super::bytes_label;

    #[test]
    fn units_and_boundaries() {
        assert_eq!(bytes_label(0), "0 B");
        assert_eq!(bytes_label(512), "512 B");
        assert_eq!(bytes_label(1023), "1023 B");
        assert_eq!(bytes_label(1024), "1.00 KiB");
        assert_eq!(bytes_label(1536), "1.50 KiB");
        assert_eq!(bytes_label(1024 * 1024), "1.00 MiB");
        assert_eq!(bytes_label((12.34 * 1048576.0) as u64 + 1), "12.34 MiB");
        assert_eq!(bytes_label(1024 * 1024 * 1024), "1.00 GiB");
        assert_eq!(bytes_label((8.89 * 1073741824.0) as u64 + 1), "8.89 GiB");
        assert_eq!(bytes_label(1u64 << 40), "1.00 TiB");
        assert_eq!(bytes_label((1.2 * 1099511627776.0) as u64 + 1), "1.20 TiB");
    }

    #[test]
    fn missing_dir_is_zero() {
        assert_eq!(super::dir_size(std::path::Path::new("/nonexistent/hdsync-x")), 0);
    }
}

#[cfg(test)]
pub fn start_upfront(
    tools: &Tools,
    path: &Path,
    stream: &AudioStream,
    matched: Option<MatchTo>,
    ctx: &egui::Context,
) -> Arc<PcmSource> {
    start_upfront_id(tools, path, &FileId::of(path), stream, matched, ctx)
}

/// Starts decoding (or loading the cached mixdown of) `path` in the background; `id` is the file's identity
/// taken earlier (see `FileId`), so nothing but the small cache file is touched here.
/// With `matched`, the file is first brought to those channels like the export does (see `decode_upfront`).
pub fn start_upfront_id(
    tools: &Tools,
    path: &Path,
    id: &FileId,
    stream: &AudioStream,
    matched: Option<MatchTo>,
    ctx: &egui::Context,
) -> Arc<PcmSource> {
    let rate = if stream.sample_rate == 0 { 48_000 } else { stream.sample_rate };
    let cache = cache_file(path, id, stream, rate, matched.as_ref());
    let cached = cache_info(&cache, rate);
    let cached_len = cached.map(|(_, n)| n);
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
    });
    let src = source.clone();
    let ctx = ctx.clone();
    let tools = tools.clone();
    let path = path.to_path_buf();
    let stream = stream.clone();
    std::thread::Builder::new()
        .name("upfront-decode".into())
        .spawn(move || {
            let result = if let Some((offset, count)) = cached {
                load_cache(&src, &cache, offset, count, &ctx)
            } else {
                decode_upfront(&src, &tools, &path, &stream, matched.as_ref(), &cache, &ctx)
            };
            src.finish(result.err());
            ctx.request_repaint();
        })
        .expect("spawn decoder thread");
    source
}

fn load_cache(src: &PcmSource, cache: &Path, offset: u64, count: u64, ctx: &egui::Context) -> Result<(), String> {
    let mut file = std::fs::File::open(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
    file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    let mut file = file.take(count * 2);
    let mut buf = vec![0u8; 1 << 20];
    let mut samples = Vec::new();
    loop {
        if src.progress.cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        le_to_i16(&buf[..n & !1], &mut samples);
        src.push(&samples);
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

/// Kills and reaps its processes when dropped (an early return, a cancel).
struct Children(Vec<std::process::Child>);

impl Drop for Children {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn stderr_thread(stderr: Option<std::process::ChildStderr>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_string(&mut s);
        }
        s
    })
}

/// Decodes to the mono s16 cache. Without `matched` it is one ffmpeg with `-ac 1`. With it, the export's
/// decoding of the original (to the second track's channels, f32) is piped into a second ffmpeg that folds
/// that to mono, so the levels are what the export mixes in.
fn decode_upfront(
    src: &PcmSource,
    tools: &Tools,
    path: &Path,
    stream: &AudioStream,
    matched: Option<&MatchTo>,
    cache: &Path,
    ctx: &egui::Context,
) -> Result<(), String> {
    let mut kids = Children(Vec::new());
    let mut err_readers = Vec::new();
    let mut mono = ffmpeg::command(&tools.ffmpeg);
    mono.args(["-hide_banner", "-nostdin"]);
    match matched {
        None => {
            mono.args(["-v", "error", "-drc_scale", "0", "-i"]).arg(path);
            mono.args(["-map", &format!("0:a:{}", stream.audio_index), "-vn", "-sn", "-dn"]);
            mono.args(["-ar", &src.rate.to_string()]);
        }
        Some(m) => {
            let mut first = export::original_decode_command(tools, path, stream, m.channels as usize, &m.layout, m.downmix, None);
            first.stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = first.spawn().map_err(|e| trf!("cannot run ffmpeg: {error}", error = e))?;
            let pipe = child.stdout.take().unwrap();
            err_readers.push(stderr_thread(child.stderr.take()));
            kids.0.push(child);
            mono.args(["-v", "error", "-f", "f32le", "-ar", &src.rate.to_string()]);
            if m.layout.is_empty() {
                mono.args(["-ac", &m.channels.to_string()]);
            } else {
                mono.args(["-ch_layout", &m.layout]);
            }
            mono.args(["-i", "-"]).stdin(Stdio::from(pipe));
        }
    }
    mono.args(["-ac", "1", "-c:a", "pcm_s16le", "-f", "s16le", "pipe:1"]).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = mono.spawn().map_err(|e| trf!("cannot run ffmpeg: {error}", error = e))?;
    let mut stdout = child.stdout.take().unwrap();
    err_readers.push(stderr_thread(child.stderr.take()));
    kids.0.push(child);

    let _ = std::fs::create_dir_all(cache_dir());
    let partial = cache.with_extension("partial");
    let mut out_file = std::fs::File::create(&partial).ok().and_then(|mut f| {
        f.write_all(&wav_header(src.rate, 0)).ok()?;
        Some(std::io::BufWriter::new(f))
    });
    let mut data_bytes = 0u64;

    let mut buf = vec![0u8; 1 << 16];
    let mut carry: Option<u8> = None;
    let mut bytes = Vec::with_capacity(buf.len() + 1);
    let mut samples = Vec::new();
    loop {
        if src.progress.cancel.load(Ordering::Relaxed) {
            drop(kids);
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
            if data_bytes + bytes.len() as u64 > WAV_MAX_DATA {
                crate::console::log("Mixdown too long for a WAV file; not cached");
                out_file = None;
            } else if f.write_all(&bytes).is_err() {
                out_file = None;
            } else {
                data_bytes += bytes.len() as u64;
            }
        }
        le_to_i16(&bytes, &mut samples);
        src.push(&samples);
        ctx.request_repaint_after(Duration::from_millis(150));
    }
    // Every process must have succeeded (a failing first stage leaves the second with a short but "successful" run).
    let mut success = true;
    for c in &mut kids.0 {
        success &= c.wait().map_err(|e| e.to_string())?.success();
    }
    let errors: Vec<String> = err_readers.into_iter().map(|h| h.join().unwrap_or_default()).collect();
    let decoded = src.progress.done.load(Ordering::Relaxed);
    if !success && decoded == 0 {
        let _ = std::fs::remove_file(&partial);
        let last = errors.iter().find_map(|e| e.lines().rev().find(|l| !l.trim().is_empty())).unwrap_or(tr("ffmpeg failed"));
        return Err(last.to_owned());
    }
    match out_file.map(|f| f.into_inner()) {
        Some(Ok(mut file)) if success => {
            // Patch the RIFF and data sizes now that the decode is complete.
            let patched = file.seek(SeekFrom::Start(0)).is_ok()
                && file.write_all(&wav_header(src.rate, data_bytes as u32)).is_ok()
                && file.flush().is_ok();
            drop(file);
            if patched && std::fs::rename(&partial, cache).is_ok() {
                let _ = std::fs::remove_file(cache.with_extension("s16"));
            } else {
                let _ = std::fs::remove_file(&partial);
            }
        }
        _ => {
            let _ = std::fs::remove_file(&partial);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_bytes(rate: u32, samples: usize) -> Vec<u8> {
        let mut v = wav_header(rate, (samples * 2) as u32).to_vec();
        v.extend((0..samples * 2).map(|i| i as u8));
        v
    }

    fn parse(v: &[u8], rate: u32) -> Option<(u64, u64)> {
        parse_wav(&mut std::io::Cursor::new(v), rate, v.len() as u64)
    }

    #[test]
    fn wav_round_trip() {
        let h = wav_header(44100, 10);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 46);
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 88200);
        assert_eq!(parse(&wav_bytes(44100, 5), 44100), Some((44, 10)));
        assert_eq!(parse(&wav_header(44100, 0), 44100), Some((44, 0)));
    }

    #[test]
    fn wav_finds_data_after_other_chunks() {
        let mut v = wav_header(48000, 4).to_vec();
        let tail = v.split_off(36);
        v.extend_from_slice(b"LIST\x03\0\0\0abc\0");
        v.extend_from_slice(&tail);
        v.extend_from_slice(&[1, 2, 3, 4]);
        assert_eq!(parse(&v, 48000), Some((56, 4)));
    }

    #[test]
    fn wav_rejects_wrong_format() {
        let ok = wav_bytes(44100, 4);
        assert!(parse(&ok, 48000).is_none());
        let mut v = ok.clone();
        v[22] = 2;
        assert!(parse(&v, 44100).is_none());
        let mut v = ok.clone();
        v[34] = 8;
        assert!(parse(&v, 44100).is_none());
        let mut v = ok.clone();
        v[20] = 3;
        assert!(parse(&v, 44100).is_none());
        let mut v = ok.clone();
        v[0] = b'X';
        assert!(parse(&v, 44100).is_none());
        assert!(parse(&ok[..20], 44100).is_none());
    }

    #[test]
    fn wav_rejects_truncated_data() {
        let ok = wav_bytes(44100, 4);
        assert!(parse(&ok[..ok.len() - 1], 44100).is_none());
        let mut v = ok.clone();
        v[40..44].copy_from_slice(&1000u32.to_le_bytes());
        assert!(parse(&v, 44100).is_none());
    }
}
