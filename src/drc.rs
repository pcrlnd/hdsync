//! Gain and dynamic range compressor (DRC) of the original track: heard whenever the original plays (playback only)
//! and used for the gaps filled from it (playback and export).
//!
//! The compressor is a feed-forward gain computer: it listens to the original's mono mixdown (the upfront
//! decoded [`SampleSource`] of track 1, at its own rate) and only returns the linear gain to apply at each
//! sample, so playback and export, which both run it over that same mixdown, get the same gain curve.

use crate::source::SampleSource;
use eframe::egui;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub const GAIN_DB: (f64, f64) = (-24.0, 24.0);
pub const THRESHOLD_DB: (f64, f64) = (-60.0, 0.0);
pub const RATIO: (f64, f64) = (1.0, 20.0);
pub const KNEE_DB: (f64, f64) = (0.0, 24.0);
pub const ATTACK_MS: (f64, f64) = (0.1, 200.0);
pub const RELEASE_MS: (f64, f64) = (10.0, 2000.0);

/// Gain and compressor settings of the original track: heard whenever it plays, and used for every gap filled from it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OriginalFx {
    /// Output gain in dB (-24..=24), applied after the compressor.
    pub gain_db: f64,
    /// Whether the compressor is on.
    pub drc: bool,
    /// Threshold in dB (-60..=0).
    pub threshold_db: f64,
    /// Ratio, `ratio`:1 (1..=20).
    pub ratio: f64,
    /// Soft knee width in dB (0..=24).
    pub knee_db: f64,
    /// Attack time in ms (0.1..=200).
    pub attack_ms: f64,
    /// Release time in ms (10..=2000).
    pub release_ms: f64,
}

impl Default for OriginalFx {
    fn default() -> Self {
        Self { gain_db: 0.0, drc: false, threshold_db: -24.0, ratio: 3.0, knee_db: 6.0, attack_ms: 10.0, release_ms: 200.0 }
    }
}

fn clamp(v: f64, (lo, hi): (f64, f64)) -> f64 {
    if v.is_nan() { lo } else { v.clamp(lo, hi) }
}

impl OriginalFx {
    /// The same settings with every value inside its range.
    pub fn clamped(self) -> Self {
        Self {
            gain_db: clamp(self.gain_db, GAIN_DB),
            drc: self.drc,
            threshold_db: clamp(self.threshold_db, THRESHOLD_DB),
            ratio: clamp(self.ratio, RATIO),
            knee_db: clamp(self.knee_db, KNEE_DB),
            attack_ms: clamp(self.attack_ms, ATTACK_MS),
            release_ms: clamp(self.release_ms, RELEASE_MS),
        }
    }

    /// No gain and no compressor: the original is heard exactly as it is.
    pub fn is_neutral(&self) -> bool {
        !self.drc && self.static_gain() == 1.0
    }

    /// The static gain (linear), without the compressor.
    pub fn static_gain(&self) -> f32 {
        10f64.powf(clamp(self.gain_db, GAIN_DB) / 20.0) as f32
    }
}

/// How long before a play position the compressor is started so its state has settled: 0 when it is off,
/// else ten times attack plus release, within 1..=30 s.
pub fn preroll_seconds(fx: &OriginalFx) -> f64 {
    if !fx.drc {
        return 0.0;
    }
    let fx = fx.clamped();
    (10.0 * (fx.attack_ms + fx.release_ms) / 1000.0).clamp(1.0, 30.0)
}

/// The gain computer (Giannoulis, Massberg, Reiss 2012: soft knee, smoothing in the dB domain).
pub struct Compressor {
    drc: bool,
    threshold: f64,
    ratio: f64,
    knee: f64,
    attack: f64,
    release: f64,
    /// Smoothed gain reduction in dB (<= 0).
    smoothed: f64,
    /// Static gain in dB.
    gain_db: f64,
    constant: f32,
}

impl Compressor {
    pub fn new(fx: &OriginalFx, rate: u32) -> Self {
        let fx = fx.clamped();
        let rate = rate.max(1) as f64;
        let coef = |ms: f64| (-1.0 / (ms / 1000.0 * rate)).exp();
        Self {
            drc: fx.drc,
            threshold: fx.threshold_db,
            ratio: fx.ratio,
            knee: fx.knee_db,
            attack: coef(fx.attack_ms),
            release: coef(fx.release_ms),
            smoothed: 0.0,
            gain_db: fx.gain_db,
            constant: fx.static_gain(),
        }
    }

    /// The static curve: output level in dB for input level `l` in dB.
    fn curve(&self, l: f64) -> f64 {
        let (t, r, w) = (self.threshold, self.ratio, self.knee);
        let over = l - t;
        if 2.0 * over < -w {
            l
        } else if w > 0.0 && 2.0 * over.abs() <= w {
            l + (1.0 / r - 1.0) * (over + w / 2.0).powi(2) / (2.0 * w)
        } else {
            t + over / r
        }
    }

    /// For simulations (see `match_fx`): the gain reduction in dB (<= 0) the static curve gives at input level `l` dB.
    pub fn reduction_db(&self, l: f64) -> f64 {
        self.curve(l) - l
    }

    /// For simulations: the smoothing coefficients (attack, release).
    pub fn coefficients(&self) -> (f64, f64) {
        (self.attack, self.release)
    }

    /// Takes one mono sample, returns the linear gain to apply at it (the static gain included).
    pub fn next(&mut self, x: f32) -> f32 {
        if !self.drc {
            return self.constant;
        }
        db_to_gain(self.next_db(x))
    }

    /// Like [`Self::next`], but the gain in dB (the compressor must be on).
    fn next_db(&mut self, x: f32) -> f64 {
        let l = 20.0 * (x.abs() as f64).max(1e-9).log10();
        let g = self.curve(l) - l;
        let coef = if g < self.smoothed { self.attack } else { self.release };
        self.smoothed = coef * self.smoothed + (1.0 - coef) * g;
        self.smoothed + self.gain_db
    }
}

fn db_to_gain(db: f64) -> f32 {
    10f64.powf(db / 20.0) as f32
}

const CHUNK: usize = 4096;

/// Samples per block of a [`GainEnvelope`].
pub const ENVELOPE_BLOCK: usize = 256;
/// How long the parameters must stay unchanged before an envelope is computed.
const DEBOUNCE: Duration = Duration::from_millis(150);

/// The gain curve of the compressor (static gain included) over the whole original, at block resolution, for
/// the level meter and the waveform: the lowest gain in each block of [`ENVELOPE_BLOCK`] samples as `f32`
/// (4 bytes per block: about 2.7 MB per hour at 48 kHz). It grows while the original decodes.
pub struct GainEnvelope {
    rate: u32,
    gains: RwLock<Vec<f32>>,
    complete: AtomicBool,
}

impl GainEnvelope {
    fn new(rate: u32) -> Self {
        Self { rate: rate.max(1), gains: RwLock::new(Vec::new()), complete: AtomicBool::new(false) }
    }

    /// The gain at time `t` seconds; `None` while that block has not been computed yet.
    pub fn gain_at(&self, t: f64) -> Option<f32> {
        let idx = (t * self.rate as f64).round().max(0.0) as usize;
        let gains = self.gains.read().unwrap();
        // Past the end of a finished envelope the last gain holds.
        match gains.get(idx / ENVELOPE_BLOCK) {
            Some(g) => Some(*g),
            None if self.is_complete() => gains.last().copied(),
            None => None,
        }
    }

    /// True once the whole original is covered.
    pub fn is_complete(&self) -> bool {
        self.complete.load(Ordering::Acquire)
    }

    /// Runs the compressor over `src` (as playback and export do, from sample 0) and fills `env`, following the
    /// decoding as it progresses. Returns early when `cancel` is set. `progress` is called after each stretch.
    fn compute(src: &dyn SampleSource, fx: &OriginalFx, env: &GainEnvelope, cancel: &AtomicBool, progress: &dyn Fn()) {
        let mut comp = Compressor::new(fx, src.rate());
        let mut buf = vec![0f32; CHUNK];
        let mut pos = 0i64;
        let (mut min_db, mut in_block) = (f64::MAX, 0usize);
        let mut since_notify = 0usize;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            // `read` past the decoded part only reports success once the decoding has finished.
            let finished = src.read(src.available(), &mut [0f32; 1], false);
            let avail = src.available();
            while pos < avail {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let n = ((avail - pos) as usize).min(CHUNK);
                src.read(pos, &mut buf[..n], false);
                let mut done = Vec::with_capacity(n / ENVELOPE_BLOCK + 1);
                for &x in &buf[..n] {
                    min_db = min_db.min(comp.next_db(x));
                    in_block += 1;
                    if in_block == ENVELOPE_BLOCK {
                        done.push(db_to_gain(min_db));
                        (min_db, in_block) = (f64::MAX, 0);
                    }
                }
                env.gains.write().unwrap().extend(done);
                pos += n as i64;
                since_notify += n;
                if since_notify >= 1 << 21 {
                    since_notify = 0;
                    progress();
                }
            }
            if finished {
                if in_block > 0 {
                    env.gains.write().unwrap().push(db_to_gain(min_db));
                }
                env.complete.store(true, Ordering::Release);
                progress();
                return;
            }
            progress();
            since_notify = 0;
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

struct Entry {
    fx: OriginalFx,
    env: Arc<GainEnvelope>,
    cancel: Arc<AtomicBool>,
}

/// The envelopes of the originals, one per source, for the current compressor settings.
#[derive(Default)]
pub struct EnvelopeCache {
    entries: Mutex<HashMap<u64, Entry>>,
    version: Arc<AtomicU64>,
    ctx: Arc<Mutex<Option<egui::Context>>>,
}

impl EnvelopeCache {
    /// The context to repaint when an envelope gets (more) ready.
    pub fn set_context(&self, ctx: &egui::Context) {
        *self.ctx.lock().unwrap() = Some(ctx.clone());
    }

    /// Changes whenever an envelope has grown or finished.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// The envelope of `src` for `fx`, or `None` when the compressor is off (the gain is then constant). A new
    /// envelope is started in the background once the settings have been unchanged for 150 ms; a computation for
    /// older settings is cancelled. Never blocks; the envelope returned may still be empty or incomplete.
    pub fn get(&self, src: &Arc<dyn SampleSource>, fx: &OriginalFx) -> Option<Arc<GainEnvelope>> {
        let fx = fx.clamped();
        let id = src.id();
        let mut entries = self.entries.lock().unwrap();
        if !fx.drc {
            if let Some(old) = entries.remove(&id) {
                old.cancel.store(true, Ordering::Relaxed);
            }
            return None;
        }
        if let Some(e) = entries.get(&id) {
            if e.fx == fx {
                return Some(e.env.clone());
            }
            e.cancel.store(true, Ordering::Relaxed);
        }
        let env = Arc::new(GainEnvelope::new(src.rate()));
        let cancel = Arc::new(AtomicBool::new(false));
        entries.insert(id, Entry { fx, env: env.clone(), cancel: cancel.clone() });
        let (src, version, ctx) = (src.clone(), self.version.clone(), self.ctx.clone());
        let job_env = env.clone();
        let _ = std::thread::Builder::new().name("drc-envelope".into()).spawn(move || {
            std::thread::sleep(DEBOUNCE);
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            GainEnvelope::compute(src.as_ref(), &fx, &job_env, &cancel, &|| {
                version.fetch_add(1, Ordering::AcqRel);
                if let Some(c) = ctx.lock().unwrap().as_ref() {
                    c.request_repaint();
                }
            });
        });
        Some(env)
    }

    /// Drops the envelope of a source that is gone.
    pub fn forget(&self, id: u64) {
        if let Some(old) = self.entries.lock().unwrap().remove(&id) {
            old.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// The gain curve over the original's mixdown, advanced sequentially and queried by time: the gain at time `t`
/// is the compressor's output at source sample `round(t * rate)`. Queries must not go backwards (an earlier
/// time than the last one gets the last gain).
pub struct GainCurve {
    src: Arc<dyn SampleSource>,
    comp: Compressor,
    rate: f64,
    /// Index of the next sample to feed to the compressor.
    next: i64,
    /// Gain at sample `next - 1` (the constant gain when the compressor is off).
    last: f32,
    buf: Vec<f32>,
}

impl GainCurve {
    /// The curve of `fx` over `src`, starting at sample `from` (0 for the export; the pre-roll start for playback).
    pub fn new(src: Arc<dyn SampleSource>, fx: &OriginalFx, from: i64) -> Self {
        let rate = src.rate().max(1);
        Self { comp: Compressor::new(fx, rate), rate: rate as f64, src, next: from.max(0), last: fx.static_gain(), buf: vec![0.0; CHUNK] }
    }

    /// The first sample to run the compressor from for a query starting at time `start`.
    pub fn preroll_sample(rate: u32, start: f64, fx: &OriginalFx) -> i64 {
        (((start - preroll_seconds(fx)).max(0.0)) * rate as f64).round() as i64
    }

    /// The gain at time `t` seconds (blocks until the source has decoded what is needed).
    pub fn gain_at(&mut self, t: f64) -> f32 {
        if !self.comp.drc {
            return self.comp.constant;
        }
        let idx = (t * self.rate).round().max(0.0) as i64;
        while self.next <= idx {
            let n = ((idx + 1 - self.next) as usize).min(CHUNK);
            self.src.read(self.next, &mut self.buf[..n], true);
            for &x in &self.buf[..n] {
                self.last = self.comp.next(x);
            }
            self.next += n as i64;
        }
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn db(g: f32) -> f64 {
        20.0 * (g as f64).log10()
    }

    fn on() -> OriginalFx {
        OriginalFx { drc: true, ..OriginalFx::default() }
    }

    #[test]
    fn constant_level_above_threshold_settles_to_static_gain() {
        // -6 dB with threshold -24, ratio 3, knee 6: output -24 + 18/3 = -18 -> gain -12 dB.
        let mut c = Compressor::new(&on(), RATE);
        let x = 10f32.powf(-6.0 / 20.0);
        let mut g = 1.0;
        for _ in 0..RATE {
            g = c.next(x);
        }
        assert!((db(g) + 12.0).abs() < 1e-3, "{}", db(g));
    }

    #[test]
    fn sine_above_threshold_settles_near_static_gain() {
        let mut c = Compressor::new(&on(), RATE);
        let mut lo = f64::MAX;
        let mut hi = f64::MIN;
        for i in 0..RATE as usize * 2 {
            let x = (i as f64 * 1000.0 / RATE as f64 * std::f64::consts::TAU).sin() as f32 * 0.5;
            let g = db(c.next(x));
            if i > RATE as usize {
                lo = lo.min(g);
                hi = hi.max(g);
            }
        }
        // Peak -6 dBFS: -12 dB of gain at the peaks, a little less between them.
        assert!(lo > -12.5 && lo < -10.0, "{lo}");
        assert!(hi < -6.0, "{hi}");
    }

    #[test]
    fn below_threshold_is_unity_times_gain() {
        let fx = OriginalFx { gain_db: 6.0, ..on() };
        let mut c = Compressor::new(&fx, RATE);
        let x = 10f32.powf(-50.0 / 20.0);
        let mut g = 0.0;
        for _ in 0..1000 {
            g = c.next(x);
        }
        assert!((db(g) - 6.0).abs() < 1e-3);
    }

    #[test]
    fn off_is_constant() {
        let fx = OriginalFx { gain_db: -3.0, ..OriginalFx::default() };
        let mut c = Compressor::new(&fx, RATE);
        let want = 10f32.powf(-3.0 / 20.0);
        for x in [0.0, 1.0, -0.5, 0.01] {
            assert_eq!(c.next(x), want);
        }
        assert_eq!(preroll_seconds(&fx), 0.0);
        assert!((preroll_seconds(&on()) - 2.1).abs() < 1e-9);
        assert_eq!(preroll_seconds(&OriginalFx { release_ms: 2000.0, attack_ms: 200.0, ..on() }), 22.0);
    }

    #[test]
    fn attack_is_faster_than_release() {
        let mut c = Compressor::new(&on(), RATE);
        let loud = 0.5f32;
        let quiet = 0.001f32;
        let samples = |ms: f64| (ms / 1000.0 * RATE as f64) as usize;
        // After 10 ms of loud signal: at least 63% of the way to the full reduction (-12 dB or so).
        let mut g = 1.0;
        for _ in 0..samples(10.0) {
            g = c.next(loud);
        }
        let attacked = -db(g);
        for _ in 0..RATE {
            g = c.next(loud);
        }
        let full = -db(g);
        assert!(attacked > 0.6 * full, "{attacked} {full}");
        // After the same 10 ms of quiet signal the release has recovered much less.
        for _ in 0..samples(10.0) {
            g = c.next(quiet);
        }
        let released = full + db(g);
        assert!(released < 0.2 * full, "{released} {full}");
    }

    #[test]
    fn gain_curve_matches_sequential_compressor() {
        struct Ramp;
        impl SampleSource for Ramp {
            fn id(&self) -> u64 {
                1
            }
            fn rate(&self) -> u32 {
                RATE
            }
            fn len(&self) -> Option<i64> {
                None
            }
            fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
                for (i, o) in out.iter_mut().enumerate() {
                    *o = (((start + i as i64) % 5000) as f32 / 5000.0) * 0.8;
                }
                true
            }
            fn version(&self) -> u64 {
                0
            }
        }
        let fx = on();
        let mut c = Compressor::new(&fx, RATE);
        let want: Vec<f32> = (0..20_000).map(|i| c.next(((i % 5000) as f32 / 5000.0) * 0.8)).collect();
        let mut curve = GainCurve::new(Arc::new(Ramp), &fx, 0);
        for i in [0usize, 1, 5, 4999, 5000, 12_345, 19_999] {
            assert_eq!(curve.gain_at(i as f64 / RATE as f64), want[i], "{i}");
        }
    }

    /// A source that decodes in steps, to test that the envelope follows the decoding.
    struct Tone {
        len: i64,
    }
    impl SampleSource for Tone {
        fn id(&self) -> u64 {
            2
        }
        fn rate(&self) -> u32 {
            RATE
        }
        fn len(&self) -> Option<i64> {
            Some(self.len)
        }
        fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                let n = start + i as i64;
                *o = if n < 0 || n >= self.len { 0.0 } else { ((n as f64 * 0.05).sin() * (0.1 + 0.8 * ((n / 7000) % 2) as f64)) as f32 };
            }
            true
        }
        fn version(&self) -> u64 {
            0
        }
    }

    #[test]
    fn envelope_matches_gain_curve_per_block() {
        let len = 30_000 + 100;
        let src: Arc<dyn SampleSource> = Arc::new(Tone { len });
        let fx = OriginalFx { gain_db: 3.0, ..on() };
        let env = GainEnvelope::new(RATE);
        GainEnvelope::compute(src.as_ref(), &fx, &env, &AtomicBool::new(false), &|| {});
        assert!(env.is_complete());
        let mut curve = GainCurve::new(src.clone(), &fx, 0);
        let all: Vec<f32> = (0..len).map(|i| curve.gain_at(i as f64 / RATE as f64)).collect();
        for b in 0..(len as usize).div_ceil(ENVELOPE_BLOCK) {
            let block = &all[b * ENVELOPE_BLOCK..((b + 1) * ENVELOPE_BLOCK).min(all.len())];
            let want = block.iter().copied().fold(f32::MAX, f32::min);
            let got = env.gain_at((b * ENVELOPE_BLOCK) as f64 / RATE as f64).unwrap();
            assert!((got - want).abs() <= 1e-6 * want, "block {b}: {got} vs {want}");
            // Never above the gain at the block's first sample.
            assert!(got <= block[0] * (1.0 + 1e-6));
        }
        // Past the end the last gain holds; the cache gives nothing while the compressor is off.
        assert!(env.gain_at(100.0).is_some());
        let cache = EnvelopeCache::default();
        assert!(cache.get(&src, &OriginalFx::default()).is_none());
    }
}
