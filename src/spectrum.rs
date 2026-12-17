//! One spectrogram column: a Hann-windowed FFT around a point in a source.

use crate::source::SampleSource;
use realfft::RealFftPlanner;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub struct Column {
    /// Bin magnitudes divided by their mean (compare2's per-column scaling).
    /// Empty when the column lies outside the file.
    pub bins: Box<[f32]>,
    pub rms_db: f32,
    pub peak_db: f32,
}

/// Silence floor for the per-column scaling, as the RMS of white noise
/// (about -62 dBFS). Quieter columns get darker instead of being boosted.
const FLOOR_RMS: f32 = 8.0e-4;

/// The window that looked sharpest at each zoom: it shrinks by 1/sqrt(2) per zoom step (proportional to the
/// square root of the step), 40 ms at 1.25 ms/px.
const FOLLOW_ZOOM_REF_WINDOW_MS: f64 = 40.0;
const FOLLOW_ZOOM_REF_STEP_MS: f64 = 1.25;

/// The FFT window used at `step` seconds per column. With `follows`, the zoom alone sets a cap,
/// `FOLLOW_ZOOM_REF_WINDOW_MS` * sqrt(step / `FOLLOW_ZOOM_REF_STEP_MS`), snapped to the nearest of
/// `FFT_WINDOW_CHOICES` (so 10 ms is the floor); the window is the setting or that cap, whichever is shorter,
/// so it is always one of the choices.
pub fn effective_window_ms(setting: f32, step: f64, follows: bool) -> f32 {
    if !follows {
        return setting;
    }
    let step_ms = step * 1000.0;
    let cap = (FOLLOW_ZOOM_REF_WINDOW_MS * (step_ms / FOLLOW_ZOOM_REF_STEP_MS).sqrt()) as f32;
    setting.min(crate::config::nearest_fft_window(cap))
}

/// FFT length: the even length closest to `window_ms` at `rate` whose only prime factors are 2, 3 and 5
/// (fast with rustfft), within 64..=32768. This keeps the View menu's window choices distinct.
pub fn fft_size(rate: u32, window_ms: f32) -> usize {
    let target = rate as f64 * window_ms as f64 / 1000.0;
    nearest_smooth_even(target).clamp(64, 1 << 15)
}

/// The even 5-smooth number nearest to `target` (the smaller on a tie).
fn nearest_smooth_even(target: f64) -> usize {
    static LIST: OnceLock<Vec<usize>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        let limit = 1usize << 17;
        let mut v = Vec::new();
        let mut p2 = 2usize;
        while p2 <= limit {
            let mut p3 = p2;
            while p3 <= limit {
                let mut p5 = p3;
                while p5 <= limit {
                    v.push(p5);
                    p5 *= 5;
                }
                p3 *= 3;
            }
            p2 *= 2;
        }
        v.sort_unstable();
        v
    });
    let i = list.partition_point(|&x| (x as f64) < target);
    match (i.checked_sub(1).map(|j| list[j]), list.get(i).copied()) {
        (Some(lo), Some(hi)) => {
            if target - lo as f64 <= hi as f64 - target { lo } else { hi }
        }
        (Some(lo), None) => lo,
        (None, Some(hi)) => hi,
        (None, None) => 2,
    }
}

thread_local! {
    static FFT: RefCell<(RealFftPlanner<f32>, HashMap<usize, Arc<[f32]>>)> =
        RefCell::new((RealFftPlanner::new(), HashMap::new()));
}

fn db(v: f32) -> f32 {
    20.0 * v.max(1e-7).log10()
}

/// Number of source samples in the FFT window: `n`, or `n * squeeze` (even, at least 4)
/// in resample mode.
fn window_len(n: usize, squeeze: f64) -> usize {
    if squeeze == 1.0 {
        n
    } else {
        (((n as f64 * squeeze) / 2.0).round() as usize * 2).max(4)
    }
}

/// First source sample of a window of `m` samples centred on `center`.
fn window_start(center: f64, m: usize) -> i64 {
    // The tiny bias makes ties (x.5 up to float noise from `pos + k * step` sums) round the same way
    // however the column time was reached, so scrolled and preloaded columns share a key.
    (center - m as f64 / 2.0 + 1e-6).round() as i64
}

/// Computes the column whose FFT window is centred on sample `center`.
/// The window starts on a whole sample, so nothing is interpolated (interpolating at a
/// fractional position low-passes the signal by an amount that depends on the position).
/// With `squeeze` != 1 the window holds `n * squeeze` samples and the FFT is that long, so
/// bin `k` still stands for the original-pitch frequency `k * rate / n` (compare2's resample
/// mode: pitch moves by `squeeze`). Bins above `n / 2` are dropped, so `bins` may be shorter
/// than `n / 2`.
/// Returns `None` if the samples are not decoded yet.
pub fn compute(src: &dyn SampleSource, center: f64, n: usize, squeeze: f64, wait: bool) -> Option<Column> {
    let m = window_len(n, squeeze);
    let start = window_start(center, m);

    let end = start + m as i64;
    let len = src.len();
    if end <= 0 || len.is_some_and(|l| start >= l) {
        return Some(Column { bins: Box::new([]), rms_db: -200.0, peak_db: -200.0 });
    }

    let mut buf = vec![0f32; m];
    if !src.read(start, &mut buf, wait) {
        return None;
    }

    let mut sum_sq = 0f64;
    let mut peak = 0f32;
    for &v in &buf {
        sum_sq += (v as f64) * (v as f64);
        peak = peak.max(v.abs());
    }
    let rms = (sum_sq / m as f64).sqrt() as f32;

    let bins = FFT.with(|cell| {
        let (planner, windows) = &mut *cell.borrow_mut();
        let window = windows
            .entry(m)
            .or_insert_with(|| {
                (0..m)
                    .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / m as f32).cos())
                    .collect()
            })
            .clone();
        for (v, w) in buf.iter_mut().zip(window.iter()) {
            *v *= w;
        }
        let fft = planner.plan_fft_forward(m);
        let mut spectrum = fft.make_output_vec();
        fft.process(&mut buf, &mut spectrum).expect("fft length");
        // A full-scale sine gives 1.0 in its bin.
        let scale = 4.0 / m as f32;
        let keep = (m / 2).min(n / 2);
        let mut mags: Vec<f32> = spectrum[..keep].iter().map(|c| c.norm() * scale).collect();
        let mean = mags[1..].iter().sum::<f32>() / (keep - 1).max(1) as f32;
        // Mean bin magnitude of white noise at FLOOR_RMS.
        let floor = FLOOR_RMS * 4.0 * (3.0 / (8.0 * m as f32)).sqrt();
        let inv = 1.0 / mean.max(floor);
        for m in &mut mags {
            *m *= inv;
        }
        mags.into_boxed_slice()
    });

    Some(Column { bins, rms_db: db(rms), peak_db: db(peak) })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    source: u64,
    start: i64,
    n: u32,
    squeeze_bits: u64,
}

/// Columns are reused while scrolling, so they are cached by source position.
#[derive(Default)]
pub struct ColumnCache {
    map: Mutex<Inner>,
    /// The waveform pane's min / max summaries of the sources, forgotten together with their columns.
    pub waves: crate::wave::WaveCache,
    /// The compressor's gain curves of the original, forgotten together with its columns.
    pub envelopes: crate::drc::EnvelopeCache,
}

#[derive(Default)]
struct Inner {
    /// Column and the tick of its last use.
    map: HashMap<Key, (Arc<Column>, u64)>,
    tick: u64,
}

const CACHE_LIMIT: usize = 60_000;

impl ColumnCache {
    pub fn get(&self, src: &dyn SampleSource, center: f64, n: usize, squeeze: f64, wait: bool) -> Option<Arc<Column>> {
        let key = Key {
            source: src.id(),
            start: window_start(center, window_len(n, squeeze)),
            n: n as u32,
            squeeze_bits: squeeze.to_bits(),
        };
        {
            let mut g = self.map.lock().unwrap();
            g.tick += 1;
            let tick = g.tick;
            if let Some((c, used)) = g.map.get_mut(&key) {
                *used = tick;
                return Some(c.clone());
            }
        }
        let col = Arc::new(compute(src, center, n, squeeze, wait)?);
        let mut g = self.map.lock().unwrap();
        if g.map.len() >= CACHE_LIMIT {
            // Drop the least recently used half.
            let mut ticks: Vec<u64> = g.map.values().map(|(_, t)| *t).collect();
            let mid = ticks.len() / 2;
            let cut = *ticks.select_nth_unstable(mid).1;
            g.map.retain(|_, (_, t)| *t > cut);
        }
        g.tick += 1;
        let tick = g.tick;
        g.map.insert(key, (col.clone(), tick));
        Some(col)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.lock().unwrap().map.len()
    }

    pub fn forget_source(&self, id: u64) {
        self.map.lock().unwrap().map.retain(|k, _| k.source != id);
        self.waves.forget(id);
        self.envelopes.forget(id);
    }
}

#[cfg(test)]
mod window_tests {
    use super::{effective_window_ms, fft_size, nearest_smooth_even};

    use crate::config::FFT_WINDOW_CHOICES as CHOICES;

    #[test]
    fn smooth_even_nearest() {
        assert_eq!(nearest_smooth_even(1008.0), 1000);
        assert_eq!(nearest_smooth_even(2064.0), 2048);
        assert_eq!(nearest_smooth_even(4080.0), 4096);
        // Tie between 1000 and 1024 is 1012: the smaller wins.
        assert_eq!(nearest_smooth_even(1012.0), 1000);
        assert_eq!(nearest_smooth_even(1012.1), 1024);
        assert_eq!(nearest_smooth_even(1.0), 2);
    }

    #[test]
    fn sizes_48k() {
        let got: Vec<usize> = CHOICES.iter().map(|&ms| fft_size(48000, ms)).collect();
        assert_eq!(got, [480, 960, 1440, 1920, 2880, 3840, 4800, 5760]);
    }

    #[test]
    fn sizes_44k() {
        let got: Vec<usize> = CHOICES.iter().map(|&ms| fft_size(44100, ms)).collect();
        assert_eq!(got, [432, 864, 1296, 1728, 2592, 3456, 4374, 5184]);
    }

    #[test]
    fn sizes_clamped() {
        assert_eq!(fft_size(48000, 0.1), 64);
        assert_eq!(fft_size(192000, 120.0), 23040);
        assert_eq!(fft_size(192000, 1000.0), 32768);
    }

    #[test]
    fn menu_choices_distinct() {
        for rate in [44100, 48000, 96000] {
            let mut v: Vec<usize> = CHOICES.iter().map(|&ms| fft_size(rate, ms)).collect();
            assert!(v.iter().all(|n| n % 2 == 0), "{rate}");
            v.dedup();
            assert_eq!(v.len(), 8, "{rate}: {v:?}");
        }
    }

    #[test]
    fn window_follows_zoom() {
        let step = |zoom: i32| 0.010 * 2f64.powi(-zoom);
        let at = |setting: f32, z: i32| effective_window_ms(setting, step(z), true);
        let row = |setting: f32| (0..=8).map(|z| at(setting, z)).collect::<Vec<f32>>();
        assert_eq!(row(40.0), [40.0, 40.0, 40.0, 40.0, 30.0, 20.0, 10.0, 10.0, 10.0]);
        for z in -3..=3 {
            assert_eq!(at(40.0, z), 40.0, "40 ms zoom {z}");
        }
        assert_eq!(effective_window_ms(40.0, 0.08, true), 40.0);
        for z in 4..=8 {
            assert_eq!(at(30.0, z), at(40.0, z), "zoom {z}");
        }
        for z in -3..=3 {
            assert_eq!(at(30.0, z), 30.0, "30 ms zoom {z}");
        }
        assert_eq!(&row(120.0)[..3], [120.0, 80.0, 60.0]);
        assert_eq!(row(120.0), [120.0, 80.0, 60.0, 40.0, 30.0, 20.0, 10.0, 10.0, 10.0]);
        assert_eq!(at(120.0, -3), 120.0);
        for z in -8..=8 {
            assert_eq!(at(10.0, z), 10.0, "10 ms zoom {z}");
        }
        assert_eq!(effective_window_ms(40.0, 0.00001, true), 10.0);
        for z in -8..=8 {
            for setting in CHOICES {
                let got = at(setting, z);
                assert!(CHOICES.contains(&got), "{setting} ms zoom {z}: {got}");
            }
        }
        // Off: always the setting.
        assert_eq!(effective_window_ms(40.0, 0.0001, false), 40.0);
        assert_eq!(effective_window_ms(120.0, step(0), false), 120.0);
    }
}
