//! compare2's `s` search: find the offset where the two spectrograms differ least.

use crate::i18n::tr;
use crate::render::{Tracks, View};
use crate::spectrum::{self, Column, ColumnCache};
use rayon::prelude::*;
use std::sync::Arc;

/// Default number of columns of the first track that are compared (centred on the clicked time or position). The
/// pitch match and the flash that shows the range use the same span of time. The wheel changes it while an action
/// waits for a click (`Config::search_window_columns`).
pub(crate) const WINDOW: usize = 512;
/// Smallest and largest number of columns the wheel allows.
pub(crate) const MIN_WINDOW: usize = 64;
pub(crate) const MAX_WINDOW: usize = 4096;

/// The seconds a search (and a pitch match) looks at with `columns` columns of `step` seconds.
pub(crate) fn span_seconds(columns: usize, step: f64) -> f64 {
    columns as f64 * step
}

/// `columns` limited to the allowed range.
pub(crate) fn clamp_window(columns: usize) -> usize {
    columns.clamp(MIN_WINDOW, MAX_WINDOW)
}

/// The window after `notches` wheel notches (positive: larger), each one a factor of 1.25.
pub(crate) fn step_window(columns: usize, notches: i32) -> usize {
    clamp_window((columns as f64 * 1.25f64.powi(notches)).round() as usize)
}
/// Largest shift tried in each direction, in columns.
const RANGE: usize = 256;
/// Frequency bands compared per column.
const BANDS: usize = 256;

fn features(col: &Column, n: usize, rate: u32, fmax: f64, brightness: f32) -> [u8; BANDS] {
    let mut out = [0u8; BANDS];
    if col.bins.is_empty() {
        return out;
    }
    let bin_hz = rate as f64 / n as f64;
    for (i, o) in out.iter_mut().enumerate() {
        let lo = ((i as f64 * fmax / BANDS as f64) / bin_hz).floor() as usize;
        let hi = (((i + 1) as f64 * fmax / BANDS as f64) / bin_hz).ceil() as usize;
        // Bins the column lacks count as silent.
        if lo >= col.bins.len() {
            break;
        }
        let hi = hi.clamp(lo + 1, col.bins.len());
        let v = col.bins[lo..hi].iter().copied().fold(0.0, f32::max);
        *o = (v * brightness).min(255.0) as u8;
    }
    out
}

pub struct SearchResult {
    /// How much to add to the offset (seconds).
    pub delta: f64,
    /// Lowest mean squared feature difference per column and band.
    #[cfg_attr(not(test), allow(dead_code))]
    pub error: f64,
}

/// Finds how much to add to the offset (seconds), searching in steps of `step`.
pub fn run(cache: &ColumnCache, tracks: &Tracks, view: &View, step: f64, window: usize) -> Result<SearchResult, String> {
    let (Some(a), Some(b)) = (&tracks[0], &tracks[1]) else {
        return Err(tr("open two tracks first").into());
    };
    let fmax = view
        .fmax
        .min(a.rate() as f64 / 2.0)
        .min(b.rate() as f64 / 2.0 * view.squeeze(1));
    let column_features = |track: usize, src: &Arc<dyn crate::source::SampleSource>, count: usize| {
        let rate = src.rate();
        let n = spectrum::fft_size(rate, view.window_ms);
        let squeeze = view.squeeze(track);
        (0..count)
            .into_par_iter()
            .map(|i| {
                let t = view.pos + (i as f64 - (count / 2) as f64) * step;
                let s = view.source_time(track, t, view.edit.offsets[0]);
                let col = cache.get(src.as_ref(), s * rate as f64, n, squeeze, true);
                col.map(|c| features(&c, n, rate, fmax, view.brightness)).unwrap_or([0; BANDS])
            })
            .collect::<Vec<_>>()
    };
    let f1 = column_features(0, a, window);
    let f2 = column_features(1, b, window + 2 * RANGE);

    let errors: Vec<u64> = (0..=2 * RANGE)
        .into_par_iter()
        .map(|p| {
            let mut e = 0u64;
            for j in 0..window {
                let x = &f1[j];
                let y = &f2[j + p];
                let mut s = 0u32;
                for k in 0..BANDS {
                    let d = x[k] as i32 - y[k] as i32;
                    s += (d * d) as u32;
                }
                e += s as u64;
            }
            e
        })
        .collect();
    let (best, best_error) = errors
        .iter()
        .enumerate()
        .min_by_key(|(_, e)| **e)
        .map(|(p, e)| (p, *e))
        .unwrap_or((RANGE, 0));
    Ok(SearchResult {
        delta: (best as f64 - RANGE as f64) * step,
        error: best_error as f64 / (window * BANDS) as f64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ColorScheme, Envelope, StretchMode};
    use crate::cut::Edit;

    #[test]
    #[ignore]
    fn real_files_resample_wins() {
        let Some(tracks) = crate::testutil::load_tracks() else { return };
        let cache = ColumnCache::default();
        let mut view = View {
            pos: 60.0,
            edit: Edit::new(0.0),
            step: 0.010,
            mode: StretchMode::Resample,
            ratio: (24000.0 / 1001.0) / 25.0,
            fmax: 8000.0,
            log_freq: false,
            window_ms: 43.0,
            brightness: 32.0,
            envelope: Envelope::Rms,
            scheme: ColorScheme::HdaudioTools,
            custom: [eframe::egui::Color32::BLACK; 3],
            light: false,
            low_at_top: true,
            meter_down: false,
            meter_linear: false,
            pane_order: [0, 1, 2],
            u_lo: 0.0,
            u_hi: 1.0,
            shown: [true, true],
        };
        let mut rows: Vec<(String, f64, f64)> = Vec::new();
        for mode in [StretchMode::Resample, StretchMode::TimeStretch, StretchMode::Untouched] {
            view.mode = mode;
            view.edit.offsets[0] = 0.0;
            let r = run(&cache, &tracks, &view, 0.010, WINDOW).unwrap();
            view.edit.offsets[0] += r.delta;
            let r = run(&cache, &tracks, &view, 0.010, WINDOW).unwrap();
            view.edit.offsets[0] += r.delta;
            rows.push((format!("{mode:?}"), view.edit.offsets[0], r.error));
            if mode == StretchMode::Resample {
                let r = run(&cache, &tracks, &view, 0.001, WINDOW).unwrap();
                rows.push(("Resample (1 ms step)".into(), view.edit.offsets[0] + r.delta, r.error));
            }
        }
        println!("{:<22} {:>12} {:>12}", "mode", "offset ms", "error");
        for (m, o, e) in &rows {
            println!("{m:<22} {:>12.3} {e:>12.3}", o * 1000.0);
        }
        let resample = &rows[0];
        let others = [&rows[2], &rows[3]];
        assert!(others.iter().all(|r| resample.2 < r.2), "Resample error is not the lowest");
        assert!(resample.1.abs() < 0.05, "Resample offset too large: {}", resample.1);
    }

    #[test]
    fn window_steps_and_clamps() {
        assert_eq!(step_window(512, 0), 512);
        assert_eq!(step_window(512, 1), 640);
        assert_eq!(step_window(512, -1), 410);
        assert_eq!(step_window(512, 100), MAX_WINDOW);
        assert_eq!(step_window(512, -100), MIN_WINDOW);
        assert_eq!(clamp_window(0), MIN_WINDOW);
        assert_eq!(clamp_window(10_000), MAX_WINDOW);
        assert_eq!(span_seconds(512, 0.01), 5.12);
    }
}
