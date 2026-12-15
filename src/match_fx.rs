//! "Match to second track": sets the original's gain and compressor so that the original's level behaves like the
//! second track's.
//!
//! Both tracks are measured on up to 400 s of excerpts taken where exactly one segment of the second track
//! plays at full gain and no gap is filled (so the same stretch of film is heard on both). The loudness of
//! 400 ms windows (100 ms hop), K-weighted as in LUFS (BS.1770), is compared as a distribution (quantiles), not
//! window by window: the voices differ and the alignment may be rough. A candidate compressor is simulated with
//! the real compressor's curve and smoothing (`drc::Compressor`) over the original's excerpts (in steps of 4
//! samples, which is fast but overestimates the gain reduction a little); the best static gain for it is the
//! median difference of the quantiles, the loss the mean absolute difference left. At the end the chosen
//! settings are run with the real compressor, sample by sample, and the gain is corrected by the median
//! difference that is left. The peaks and the share over 0 dBFS use the plain samples.

use crate::config::StretchMode;
use crate::cut::Edit;
use crate::drc::{self, Compressor, OriginalFx};
use crate::render::{second_time, timeline_time};
use crate::source::SampleSource;
use rayon::prelude::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

const NOT_ENOUGH: &str = "Not enough audio where both tracks play to match them";
pub const CANCELLED: &str = "cancelled";

/// Samples per block: the original's energy is scaled by the compressor's mean gain over each.
const BLOCK: usize = 64;
/// Samples per simulation step: the compressor sees the loudest sample of each (the gain reduction only grows
/// with the level), which is 4 times faster and within a fraction of a dB of going sample by sample.
const STEP: usize = 4;
/// Length and hop of the level windows, in seconds.
const WINDOW_S: f64 = 0.4;
const HOP_S: f64 = 0.1;
/// Windows below this level (dBFS, K-weighted) are silence and left out, per track.
const GATE_DB: f32 = -60.0;
/// Longest excerpt, shortest excerpt, most excerpts and most seconds of excerpts.
const PIECE_MAX_S: f64 = 10.0;
const PIECE_MIN_S: f64 = 2.0;
const PIECES_MAX: usize = 80;
const TOTAL_MAX_S: f64 = 400.0;
/// Least usable time, and the least windows per track that must survive the gate.
const USABLE_MIN_S: f64 = 5.0;
const WINDOWS_MIN: usize = 45;
/// The pre-roll the simulation uses is at most this long.
const PREROLL_MAX_S: f64 = 6.0;
/// At most this many bytes of per-sample level indices.
const INDEX_BUDGET: usize = 120_000_000;
/// The input level of a sample is quantised to 0.05 dB between -120 and +6 dB.
const LEVEL_LO: f64 = -120.0;
const LEVEL_STEP: f64 = 0.05;
const LEVELS: usize = 2521;
/// The search range of the compressor.
const SEARCH_THRESHOLD: (f64, f64) = (-50.0, -6.0);
const SEARCH_RATIO: (f64, f64) = (1.0, 10.0);
/// The compressor is used only when it lowers the loss by at least this much (dB) and this fraction.
const MIN_GAIN_DB: f64 = 0.5;
const MIN_GAIN_FRACTION: f64 = 0.2;
/// Candidates this close to the best loss (5 % or this many dB, whichever is more) count as equally good.
const TOLERANCE_DB: f64 = 0.1;
/// Ratios above this are avoided unless they cost more than `RATIO_COST_DB` of loss.
const RATIO_SOFT_MAX: f64 = 6.0;
const RATIO_COST_DB: f64 = 0.3;

/// The outcome of a match.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matched {
    /// The settings: gain, and compressor on with its threshold and ratio, or off with the user's values kept.
    pub fx: OriginalFx,
    /// Mean absolute difference (dB) between the quantiles of the two tracks' levels before (original unchanged) ...
    pub loss_before: f64,
    /// ... and after the settings.
    pub loss_after: f64,
    /// The loss with the best gain alone (no compressor).
    pub loss_gain_only: f64,
    /// The best gain was outside the gain's range and has been limited.
    pub gain_limited: bool,
    /// Seconds of audio measured on each track.
    pub seconds: f64,
    /// The loss with the real per-sample compressor (the search uses a 4-sample shortcut); with the compressor on,
    /// `loss_after` is this value.
    pub loss_exact: f64,
    /// Highest sample of the processed original (mono mixdown, measured excerpts), dBFS.
    pub peak_db: f64,
    /// Share (0..1) of its samples above 0 dBFS.
    pub over_share: f64,
    /// The second track's highest sample in its excerpts, dBFS.
    pub second_peak_db: f64,
}

/// One candidate compressor of the search.
#[derive(Clone, Copy, Debug)]
pub struct Cand {
    pub threshold: f64,
    pub ratio: f64,
    /// Best static gain for it (read by the tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub gain: f64,
    pub loss: f64,
    /// Mean gain reduction (dB, >= 0) over the measured blocks.
    pub reduction: f64,
}

/// What the final gain correction did (read by the tests).
#[derive(Clone, Copy, Debug, Default)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct Correction {
    /// The exact loss before the correction, and the median difference (dB) left after it.
    pub loss_before: f64,
    pub median_left: f64,
}

/// A stretch of the timeline played by segment `k` alone.
#[derive(Clone, Copy, Debug)]
struct Piece {
    a: f64,
    b: f64,
    k: usize,
}

fn subtract(ranges: Vec<(f64, f64)>, cut: (f64, f64)) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for (a, b) in ranges {
        if cut.1 <= a || cut.0 >= b {
            out.push((a, b));
            continue;
        }
        if cut.0 > a {
            out.push((a, cut.0));
        }
        if cut.1 < b {
            out.push((cut.1, b));
        }
    }
    out
}

/// The timeline ranges where one segment of the second track is audible at full gain, no fill is heard, and
/// both tracks have audio (`dur0`, `dur1`: their lengths in seconds).
fn usable_ranges(edit: &Edit, mode: StretchMode, ratio: f64, dur0: f64, dur1: f64) -> Vec<(f64, f64, usize)> {
    // Neither an original fill nor a repeat copy may be heard.
    let mut fills = edit.fill_ranges();
    fills.extend(edit.joins().iter().filter_map(|j| j.repeat_range()));
    let mut out = Vec::new();
    let mut gains = Vec::new();
    for k in 0..edit.len() {
        let off = edit.offsets[k];
        // Removed audio is not part of any segment; the fades at the head and the tail are not usable either.
        let lo = if k == 0 { edit.head_fade().map_or(f64::NEG_INFINITY, |f| f.1) } else { edit.join(k - 1).b_fade.1 };
        let hi = if k < edit.cuts.len() { edit.join(k).a_fade.0 } else { edit.tail_fade().map_or(f64::INFINITY, |f| f.0) };
        let (s_lo, s_hi) = (timeline_time(mode, ratio, 0.0, off), timeline_time(mode, ratio, dur1, off));
        let lo = lo.max(0.0).max(s_lo.min(s_hi));
        let hi = hi.min(dur0).min(s_lo.max(s_hi));
        if hi <= lo {
            continue;
        }
        let mut ranges = vec![(lo, hi)];
        for &f in &fills {
            ranges = subtract(ranges, f);
        }
        for (a, b) in ranges {
            // Make sure nothing else is audible there (segments much shorter than their fades).
            let clean = [a + 1e-6, (a + b) / 2.0, b - 1e-6].iter().all(|&t| {
                edit.gains(t, &mut gains);
                gains.len() == 1 && gains[0].0 == crate::cut::Voice::Segment(k) && gains[0].1 >= 0.9999 && edit.fill_gain(t) == 0.0
            });
            if clean && b > a {
                out.push((a, b, k));
            }
        }
    }
    out
}

/// Chops the ranges into pieces of at most 10 s (none shorter than 2 s).
fn chop(ranges: &[(f64, f64, usize)]) -> Vec<Piece> {
    let mut out = Vec::new();
    for &(a, b, k) in ranges {
        let len = b - a;
        if len < PIECE_MIN_S {
            continue;
        }
        let n = (len / PIECE_MAX_S).ceil().max(1.0) as usize;
        let each = len / n as f64;
        for i in 0..n {
            out.push(Piece { a: a + i as f64 * each, b: a + (i + 1) as f64 * each, k });
        }
    }
    out
}

/// At most 80 pieces and 400 s of them, spread evenly.
fn select(pieces: Vec<Piece>) -> Vec<Piece> {
    let total = |p: &[Piece]| p.iter().map(|p| p.b - p.a).sum::<f64>();
    if pieces.len() <= PIECES_MAX && total(&pieces) <= TOTAL_MAX_S {
        return pieces;
    }
    let n = pieces.len();
    let mut c = n.min(PIECES_MAX);
    loop {
        let chosen: Vec<Piece> = (0..c).map(|i| pieces[(((i as f64 + 0.5) * n as f64 / c as f64) as usize).min(n - 1)]).collect();
        if c == 1 || total(&chosen) <= TOTAL_MAX_S {
            return chosen;
        }
        c = (c * 9 / 10).min(c - 1);
    }
}

/// One biquad (transposed direct form II, f64 state) over `x`.
fn biquad(x: &[f32], b: [f64; 3], a: [f64; 2]) -> Vec<f32> {
    let (mut z1, mut z2) = (0f64, 0f64);
    x.iter()
        .map(|&v| {
            let v = v as f64;
            let y = b[0] * v + z1;
            z1 = b[1] * v - a[0] * y + z2;
            z2 = b[2] * v - a[1] * y;
            y as f32
        })
        .collect()
}

/// K-weighting of BS.1770 (a high shelf of +4 dB around 1.7 kHz, then a high-pass at 38 Hz), computed for any
/// sample rate from the analog prototype.
fn k_weight(x: &[f32], rate: u32) -> Vec<f32> {
    let fs = rate.max(1) as f64;
    let pi = std::f64::consts::PI;
    let (f0, g, q) = (1681.974450955533f64, 3.999843853973347f64, 0.7071752369554196f64);
    let k = (pi * f0 / fs).tan();
    let vh = 10f64.powf(g / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf_b = [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0];
    let shelf_a = [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0];
    let (f0, q) = (38.13547087602444f64, 0.5003270373238773f64);
    let k = (pi * f0 / fs).tan();
    let a0 = 1.0 + k / q + k * k;
    let hp_a = [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0];
    biquad(&biquad(x, shelf_b, shelf_a), [1.0, -2.0, 1.0], hp_a)
}

/// Energy (sum of squares) of each block of 64 samples.
fn block_energies(x: &[f32]) -> Vec<f32> {
    x.chunks_exact(BLOCK).map(|c| c.iter().map(|v| v * v).sum::<f32>()).collect()
}

/// Window length and hop in blocks.
fn window_blocks(rate: u32) -> (usize, usize) {
    let per = |s: f64| ((s * rate as f64 / BLOCK as f64).round() as usize).max(1);
    (per(WINDOW_S), per(HOP_S))
}

fn level_db(energy: f64, samples: usize) -> f32 {
    (10.0 * (energy / samples as f64).max(1e-30).log10()) as f32
}

/// Start blocks of the windows that begin at block `from` and fit into `blocks` blocks.
fn window_starts(blocks: usize, from: usize, w: usize, h: usize) -> impl Iterator<Item = usize> {
    (from..).step_by(h).take_while(move |s| s + w <= blocks)
}

/// The level in dBFS of each window of `energy` (windows from block `from` on).
fn window_levels(energy: &[f32], from: usize, w: usize, h: usize) -> Vec<(usize, f32)> {
    let mut prefix = Vec::with_capacity(energy.len() + 1);
    let mut acc = 0f64;
    prefix.push(0.0);
    for &e in energy {
        acc += e as f64;
        prefix.push(acc);
    }
    window_starts(energy.len(), from, w, h).map(|s| (s, level_db(prefix[s + w] - prefix[s], w * BLOCK))).collect()
}

/// One excerpt of the original: what the compressor simulation needs.
struct OrigExcerpt {
    /// Quantised input level of every step of 4 samples, the loudest sample of it (pre-roll included).
    index: Vec<u16>,
    /// K-weighted energy of every block of 64 samples (pre-roll included).
    energy: Vec<f32>,
    /// Start blocks of the windows that pass the gate.
    kept: Vec<usize>,
    /// Whether each block lies in a kept window (the blocks the mean gain reduction is taken over).
    cover: Vec<bool>,
    /// First sample read, the blocks of pre-roll and the samples of the excerpt proper.
    start: i64,
    pre: usize,
    main: usize,
}

fn quantise(x: f32) -> u16 {
    let l = 20.0 * x.abs().max(1e-6).log10();
    ((l as f64 - LEVEL_LO) / LEVEL_STEP).round().clamp(0.0, (LEVELS - 1) as f64) as u16
}

fn read(src: &dyn SampleSource, start: i64, n: usize) -> Vec<f32> {
    let mut buf = vec![0f32; n];
    src.read(start, &mut buf, true);
    buf
}

/// Both tracks' excerpt for `p`: the original's, and the levels of the second track's windows (gated).
fn prepare(p: &Piece, orig: &dyn SampleSource, second: &dyn SampleSource, edit: &Edit, mode: StretchMode, ratio: f64, pre_s: f64) -> (OrigExcerpt, Vec<f32>, Vec<f32>, f32) {
    let r0 = orig.rate() as f64;
    let s0 = (p.a * r0).round() as i64;
    let main = (((p.b - p.a) * r0) as usize / BLOCK) * BLOCK;
    let pre = ((pre_s * r0 / BLOCK as f64).ceil() as usize).min(s0.max(0) as usize / BLOCK);
    let x = read(orig, s0 - (pre * BLOCK) as i64, pre * BLOCK + main);
    let energy = block_energies(&k_weight(&x, orig.rate()));
    let (w0, h0) = window_blocks(orig.rate());
    let raw = window_levels(&energy, pre, w0, h0);
    let kept: Vec<usize> = raw.iter().filter(|(_, l)| *l >= GATE_DB).map(|(s, _)| *s).collect();
    let raw_kept: Vec<f32> = raw.iter().map(|(_, l)| *l).filter(|l| *l >= GATE_DB).collect();
    let mut cover = vec![false; energy.len()];
    for &k in &kept {
        cover[k..k + w0].fill(true);
    }
    let index = x.chunks_exact(STEP).map(|c| c.iter().map(|&v| quantise(v)).max().unwrap_or(0)).collect();

    let r1 = second.rate() as f64;
    let from = second_time(mode, ratio, p.a, edit.offsets[p.k]);
    let span = if mode == StretchMode::Untouched { p.b - p.a } else { (p.b - p.a) * ratio };
    let n1 = ((span * r1) as usize / BLOCK) * BLOCK;
    let y = read(second, (from * r1).round() as i64, n1);
    let (w1, h1) = window_blocks(second.rate());
    let sec: Vec<f32> = window_levels(&block_energies(&k_weight(&y, second.rate())), 0, w1, h1).into_iter().map(|(_, l)| l).filter(|l| *l >= GATE_DB).collect();
    let second_peak = y.iter().fold(0f32, |m, v| m.max(v.abs()));
    let ex = OrigExcerpt { index, energy, kept, cover, start: s0 - (pre * BLOCK) as i64, pre, main };
    (ex, raw_kept, sec, second_peak)
}

/// Quantiles 10 % .. 99 % (step 1 %) of the unsorted `levels`.
fn quantiles(mut levels: Vec<f32>) -> Vec<f64> {
    levels.sort_by(|a, b| a.total_cmp(b));
    let n = levels.len();
    (10..=99)
        .map(|p| {
            let pos = p as f64 / 100.0 * (n - 1) as f64;
            let (i, f) = (pos.floor() as usize, pos - pos.floor());
            let hi = levels[(i + 1).min(n - 1)] as f64;
            levels[i] as f64 * (1.0 - f) + hi * f
        })
        .collect()
}

/// The best static gain (median of the differences, within the gain's range) for original quantiles `o`
/// against second-track quantiles `s`: the gain, the mean absolute difference left, and whether the gain was limited.
fn fit(o: &[f64], s: &[f64]) -> (f64, f64, bool) {
    let median = median_diff(o, s);
    let gain = median.clamp(drc::GAIN_DB.0, drc::GAIN_DB.1);
    (gain, loss_at(o, s, gain), gain != median)
}

/// The median of the differences `s - o`.
fn median_diff(o: &[f64], s: &[f64]) -> f64 {
    let mut d: Vec<f64> = s.iter().zip(o).map(|(s, o)| s - o).collect();
    d.sort_by(|a, b| a.total_cmp(b));
    (d[(d.len() - 1) / 2] + d[d.len() / 2]) / 2.0
}

fn loss_at(o: &[f64], s: &[f64], gain: f64) -> f64 {
    s.iter().zip(o).map(|(s, o)| (s - o - gain).abs()).sum::<f64>() / o.len() as f64
}

/// The levels (dBFS) of the windows of an excerpt that pass the gate, after the compressor `table` (gain
/// reduction in dB per quantised input level) with smoothing coefficients `att` and `rel`; no static gain.
fn processed(ex: &OrigExcerpt, table: &[f32], (att, rel): (f32, f32), (w, _): (usize, usize), out: &mut Vec<f32>, red: &mut (f64, usize)) {
    // A step of 4 samples is 4 samples of smoothing.
    let (att, rel) = (att.powi(STEP as i32), rel.powi(STEP as i32));
    let (att_c, rel_c) = (1.0 - att, 1.0 - rel);
    let mut smoothed = 0f32;
    let mut prefix = Vec::with_capacity(ex.energy.len() + 1);
    let mut acc = 0f64;
    prefix.push(0.0);
    for (b, chunk) in ex.index.chunks_exact(BLOCK / STEP).enumerate() {
        let mut sum = 0f32;
        for &i in chunk {
            let g = table[i as usize];
            let (c, cc) = if g < smoothed { (att, att_c) } else { (rel, rel_c) };
            smoothed = c * smoothed + cc * g;
            sum += smoothed;
        }
        // Gain in dB -> energy factor.
        if ex.cover[b] {
            red.0 -= (sum / (BLOCK / STEP) as f32) as f64;
            red.1 += 1;
        }
        let factor = (sum / (BLOCK / STEP) as f32 * (0.1 * std::f32::consts::LOG2_10)).exp2();
        acc += (ex.energy[b] * factor) as f64;
        prefix.push(acc);
    }
    out.extend(ex.kept.iter().map(|&s| level_db(prefix[s + w] - prefix[s], w * BLOCK)));
}

/// The levels (dBFS) of the kept windows of an excerpt, the peak and the number of samples above 0 dBFS (and
/// of all samples, plain, not K-weighted) after the real compressor `fx` (gain included), run sample by sample;
/// the levels are K-weighted.
fn exact(ex: &OrigExcerpt, orig: &dyn SampleSource, fx: &OriginalFx, (w, _): (usize, usize)) -> (Vec<f32>, f32, usize, usize) {
    let x = read(orig, ex.start, ex.pre * BLOCK + ex.main);
    let mut comp = Compressor::new(fx, orig.rate().max(1));
    let (mut peak, mut over, mut total) = (0f32, 0usize, 0usize);
    let mut y = Vec::with_capacity(x.len());
    for (i, &v) in x.iter().enumerate() {
        let o = v * comp.next(v);
        if i >= ex.pre * BLOCK {
            peak = peak.max(o.abs());
            over += (o.abs() > 1.0) as usize;
            total += 1;
        }
        y.push(o);
    }
    let mut prefix = Vec::with_capacity(ex.energy.len() + 1);
    let mut acc = 0f64;
    prefix.push(0.0);
    for e in block_energies(&k_weight(&y, orig.rate())) {
        acc += e as f64;
        prefix.push(acc);
    }
    (ex.kept.iter().map(|&s| level_db(prefix[s + w] - prefix[s], w * BLOCK)).collect(), peak, over, total)
}

fn to_db(v: f64) -> f64 {
    20.0 * v.max(1e-9).log10()
}

/// Looks for the gain and compressor that make the original (`orig`) behave like `second`, in `edit` with the
/// stretch `mode` and `ratio`. `edit.original_fx` gives the knee, attack and release that are kept (and the
/// threshold and ratio when the compressor is not needed). Returns `Err("cancelled")` when `cancel` is set.
pub fn match_fx(orig: &dyn SampleSource, second: &dyn SampleSource, edit: &Edit, mode: StretchMode, ratio: f64, cancel: &AtomicBool) -> Result<Matched, String> {
    search(orig, second, edit, mode, ratio, cancel).map(|(m, _, _)| m)
}

/// Like [`match_fx`], with the candidates that were tried and the one chosen (index into them; None: gain only).
fn search(orig: &dyn SampleSource, second: &dyn SampleSource, edit: &Edit, mode: StretchMode, ratio: f64, cancel: &AtomicBool) -> Result<(Matched, Vec<Cand>, Correction), String> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    let secs = |src: &dyn SampleSource| src.len().unwrap_or_else(|| src.available()).max(0) as f64 / src.rate().max(1) as f64;
    let ratio = if ratio > 0.0 { ratio } else { 1.0 };
    let user = edit.original_fx.clamped();
    let r0 = orig.rate().max(1);
    let ranges = usable_ranges(edit, mode, ratio, secs(orig), secs(second));
    let mut pieces = select(chop(&ranges));
    if pieces.iter().map(|p| p.b - p.a).sum::<f64>() < USABLE_MIN_S {
        return Err(NOT_ENOUGH.into());
    }
    let pre_s = drc::preroll_seconds(&OriginalFx { drc: true, ..user }).min(PREROLL_MAX_S);
    // Keep the per-sample indices within the budget.
    while pieces.len() > 1 && pieces.iter().map(|p| ((p.b - p.a) + pre_s) * r0 as f64 * 2.0 / STEP as f64).sum::<f64>() > INDEX_BUDGET as f64 {
        pieces = pieces.into_iter().step_by(2).collect();
    }
    if cancelled() {
        return Err(CANCELLED.into());
    }
    let prepared: Vec<_> = pieces.par_iter().map(|p| prepare(p, orig, second, edit, mode, ratio, pre_s)).collect();
    if cancelled() {
        return Err(CANCELLED.into());
    }
    let seconds: f64 = pieces.iter().map(|p| p.b - p.a).sum();
    let raw: Vec<f32> = prepared.iter().flat_map(|p| p.1.iter().copied()).collect();
    let sec: Vec<f32> = prepared.iter().flat_map(|p| p.2.iter().copied()).collect();
    if raw.len() < WINDOWS_MIN || sec.len() < WINDOWS_MIN {
        return Err(NOT_ENOUGH.into());
    }
    let second_peak = prepared.iter().fold(0f32, |m, p| m.max(p.3));
    let excerpts: Vec<OrigExcerpt> = prepared.into_iter().map(|p| p.0).collect();
    let q_sec = quantiles(sec);
    let q_raw = quantiles(raw);
    let loss_before = loss_at(&q_raw, &q_sec, 0.0);
    let (gain0, loss0, limited0) = fit(&q_raw, &q_sec);

    let windows = window_blocks(r0);
    let eval = |threshold: f64, ratio: f64| -> Option<(Vec<f64>, f64)> {
        if cancelled() {
            return None;
        }
        let comp = Compressor::new(&OriginalFx { drc: true, gain_db: 0.0, threshold_db: threshold, ratio, ..user }, r0);
        // The tiny offset keeps the smoothed value away from denormal numbers, which are very slow.
        let table: Vec<f32> = (0..LEVELS).map(|i| comp.reduction_db(LEVEL_LO + i as f64 * LEVEL_STEP) as f32 + 1e-6).collect();
        let (a, r) = comp.coefficients();
        let mut levels = Vec::new();
        let mut red = (0f64, 0usize);
        for ex in &excerpts {
            if cancelled() {
                return None;
            }
            processed(ex, &table, (a as f32, r as f32), windows, &mut levels, &mut red);
        }
        Some((quantiles(levels), red.0 / red.1.max(1) as f64))
    };
    let mut tried: Vec<Cand> = Vec::new();
    let mut seen: HashSet<(i64, i64)> = HashSet::new();
    let mut run = |cands: Vec<(f64, f64)>, tried: &mut Vec<Cand>| -> Result<(), String> {
        let cands: Vec<(f64, f64)> = cands
            .into_iter()
            .map(|(t, r)| (t.clamp(SEARCH_THRESHOLD.0, SEARCH_THRESHOLD.1), r.clamp(SEARCH_RATIO.0, SEARCH_RATIO.1)))
            .filter(|&(t, r)| seen.insert(((t * 100.0).round() as i64, (r * 1000.0).round() as i64)))
            .collect();
        let results: Vec<Option<Cand>> = cands
            .par_iter()
            .map(|&(threshold, ratio)| {
                let (q, reduction) = eval(threshold, ratio)?;
                let (gain, loss, _) = fit(&q, &q_sec);
                Some(Cand { threshold, ratio, gain, loss, reduction })
            })
            .collect();
        for r in results {
            tried.push(r.ok_or_else(|| CANCELLED.to_owned())?);
        }
        Ok(())
    };
    let best_of = |tried: &[Cand]| *tried.iter().min_by(|a, b| a.loss.total_cmp(&b.loss)).unwrap();
    // Coarse grid, then two refinements around the best.
    let coarse: Vec<(f64, f64)> = (0..12)
        .flat_map(|i| [1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 10.0].map(|r| (-50.0 + 4.0 * i as f64, r)))
        .collect();
    run(coarse, &mut tried)?;
    let b = best_of(&tried);
    let fine: Vec<(f64, f64)> = (-3..=3).flat_map(|i| [0.8, 0.9, 1.0, 1.1, 1.25].map(|f| (b.threshold + i as f64, b.ratio * f))).collect();
    run(fine, &mut tried)?;
    let b = best_of(&tried);
    let finer: Vec<(f64, f64)> = (-2..=2).flat_map(|i| (-2..=2).map(move |j| (b.threshold + i as f64 * 0.5, b.ratio + j as f64 * 0.1))).collect();
    run(finer, &mut tried)?;

    let pick = choose(&tried);
    let threshold = ((pick.threshold * 2.0).round() / 2.0).clamp(drc::THRESHOLD_DB.0, drc::THRESHOLD_DB.1);
    let cratio = ((pick.ratio * 10.0).round() / 10.0).clamp(drc::RATIO.0, drc::RATIO.1);
    let (q, _) = eval(threshold, cratio).ok_or_else(|| CANCELLED.to_owned())?;
    let (gain_c, loss_c, limited_c) = fit(&q, &q_sec);

    let round_gain = |g: f64| ((g * 10.0).round() / 10.0).clamp(drc::GAIN_DB.0, drc::GAIN_DB.1) + 0.0;
    let use_drc = loss0 - loss_c >= MIN_GAIN_DB && loss_c <= loss0 * (1.0 - MIN_GAIN_FRACTION);
    let (mut fx, mut loss_after, mut limited) = if use_drc {
        let gain = round_gain(gain_c);
        (OriginalFx { gain_db: gain, drc: true, threshold_db: threshold, ratio: cratio, ..user }, loss_at(&q, &q_sec, gain), limited_c)
    } else {
        let gain = round_gain(gain0);
        (OriginalFx { gain_db: gain, drc: false, ..user }, loss_at(&q_raw, &q_sec, gain), limited0)
    };

    // One pass with the real compressor, sample by sample: the quantiles it gives, and the peaks.
    let pass = |fx: &OriginalFx| -> Result<(Vec<f64>, f32, usize, usize), String> {
        let finals: Vec<_> = excerpts.par_iter().map(|ex| exact(ex, orig, fx, windows)).collect();
        if cancelled() {
            return Err(CANCELLED.into());
        }
        let levels: Vec<f32> = finals.iter().flat_map(|f| f.0.iter().copied()).collect();
        let peak = finals.iter().fold(0f32, |m, f| m.max(f.1));
        let (over, total) = finals.iter().fold((0usize, 0usize), |a, f| (a.0 + f.2, a.1 + f.3));
        Ok((quantiles(levels), peak, over, total))
    };
    let (mut qx, mut peak, mut over, mut total) = pass(&fx)?;
    let mut loss_exact = loss_at(&qx, &q_sec, 0.0);
    let mut correction = Correction { loss_before: loss_exact, median_left: median_diff(&qx, &q_sec) };
    if fx.drc {
        // The search overestimates the gain reduction a little: fit the gain again with the real compressor.
        let want = fx.gain_db + correction.median_left;
        let gain = round_gain(want);
        if gain != fx.gain_db {
            fx.gain_db = gain;
            (qx, peak, over, total) = pass(&fx)?;
            loss_exact = loss_at(&qx, &q_sec, 0.0);
        }
        limited = want < drc::GAIN_DB.0 || want > drc::GAIN_DB.1;
        loss_after = loss_exact;
        correction.median_left = median_diff(&qx, &q_sec);
    }
    let matched = Matched {
        fx,
        loss_before,
        loss_after,
        loss_gain_only: loss0,
        gain_limited: limited,
        seconds,
        loss_exact,
        peak_db: to_db(peak as f64),
        over_share: over as f64 / total.max(1) as f64,
        second_peak_db: to_db(second_peak as f64),
    };
    Ok((matched, tried, correction))
}

/// Among the candidates about as good as the best, the one with the least gain reduction (in practice the least
/// make-up gain, so quiet noise is not lifted), then the lowest ratio. Ratios above 6:1 are left out unless
/// that costs more than 0.3 dB of loss.
fn choose(tried: &[Cand]) -> Cand {
    let min_loss = |it: &mut dyn Iterator<Item = &Cand>| it.map(|c| c.loss).fold(f64::MAX, f64::min);
    let all = min_loss(&mut tried.iter());
    let soft = min_loss(&mut tried.iter().filter(|c| c.ratio <= RATIO_SOFT_MAX));
    let limit = if soft <= all + RATIO_COST_DB { RATIO_SOFT_MAX } else { f64::MAX };
    let pool: Vec<&Cand> = tried.iter().filter(|c| c.ratio <= limit).collect();
    let best = pool.iter().map(|c| c.loss).fold(f64::MAX, f64::min);
    let tolerance = best + (best * 0.05).max(TOLERANCE_DB);
    **pool
        .iter()
        .filter(|c| c.loss <= tolerance)
        .min_by(|a, b| a.reduction.total_cmp(&b.reduction).then(a.ratio.total_cmp(&b.ratio)))
        .unwrap()
}

/// The message after a successful match.
pub fn describe(m: &Matched) -> String {
    let limit = if m.gain_limited { " (at its limit)" } else { "" };
    let mut text = if m.fx.drc {
        format!(
            "Matched to the second track: gain {:+.1} dB{limit}, compressor {:.1} dB, {:.1}:1",
            m.fx.gain_db, m.fx.threshold_db, m.fx.ratio
        )
    } else {
        format!("Matched to the second track: gain {:+.1} dB{limit} (no compressor needed)", m.fx.gain_db)
    };
    if m.peak_db > 0.0 {
        text += &format!("; loud peaks reach {:+.1} dBFS and can clip", m.peak_db);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::{GapFill, GapMode};

    const RATE: u32 = 16_000;

    struct Mem(Vec<f32>);

    impl SampleSource for Mem {
        fn id(&self) -> u64 {
            3
        }
        fn rate(&self) -> u32 {
            RATE
        }
        fn len(&self) -> Option<i64> {
            Some(self.0.len() as i64)
        }
        fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                let n = start + i as i64;
                *o = if n >= 0 { self.0.get(n as usize).copied().unwrap_or(0.0) } else { 0.0 };
            }
            true
        }
        fn version(&self) -> u64 {
            0
        }
    }

    /// Noise whose level wanders between -55 and -8 dBFS in steps of 0.3 s.
    fn material(seconds: f64, seed: u64) -> Vec<f32> {
        let mut state = seed;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 33) as f64) / (1u64 << 31) as f64
        };
        let step = (0.3 * RATE as f64) as usize;
        let n = (seconds * RATE as f64) as usize;
        let mut out = Vec::with_capacity(n);
        let mut amp = 0.0;
        for i in 0..n {
            if i % step == 0 {
                let db = -55.0 + 47.0 * next();
                amp = 10f64.powf(db / 20.0) * 3f64.sqrt();
            }
            out.push(((next() * 2.0 - 1.0) * amp) as f32);
        }
        out
    }

    fn compress(x: &[f32], fx: &OriginalFx) -> Vec<f32> {
        let mut c = Compressor::new(fx, RATE);
        x.iter().map(|&v| v * c.next(v)).collect()
    }

    fn run(orig: Vec<f32>, second: Vec<f32>, edit: &Edit) -> Result<Matched, String> {
        match_fx(&Mem(orig), &Mem(second), edit, StretchMode::Untouched, 1.0, &AtomicBool::new(false))
    }

    #[test]
    fn half_amplitude_is_gain_only() {
        let x = material(120.0, 1);
        let y: Vec<f32> = x.iter().map(|v| v * 0.5).collect();
        let m = run(x, y, &Edit::new(0.0)).unwrap();
        assert!((m.fx.gain_db + 6.0).abs() < 0.3, "{m:?}");
        assert!(!m.fx.drc, "{m:?}");
        assert!(m.loss_after < m.loss_before);
        println!("{} / {m:?}", describe(&m));
    }

    #[test]
    fn finds_the_compressor_of_the_second_track() {
        let x = material(120.0, 2);
        let fx = OriginalFx { drc: true, threshold_db: -30.0, ratio: 4.0, gain_db: -5.0, ..OriginalFx::default() };
        let y = compress(&x, &fx);
        let start = std::time::Instant::now();
        let m = run(x, y, &Edit::new(0.0)).unwrap();
        println!("{} / {m:?} in {:.2?}", describe(&m), start.elapsed());
        assert!(m.fx.drc, "{m:?}");
        assert!(m.fx.threshold_db > -45.0 && m.fx.ratio <= 6.0, "{m:?}");
        assert!(m.loss_exact < 1.5, "{m:?}");
        assert!(m.loss_after < 1.0, "{m:?}");
        assert!(m.loss_before > 3.0, "{m:?}");
    }

    #[test]
    fn cannot_make_the_original_more_dynamic() {
        let x = material(120.0, 3);
        let fx = OriginalFx { drc: true, threshold_db: -30.0, ratio: 4.0, ..OriginalFx::default() };
        let y = x.clone();
        let m = run(compress(&x, &fx), y, &Edit::new(0.0)).unwrap();
        assert!(!m.fx.drc, "{m:?}");
    }

    #[test]
    fn loud_gain_reports_peaks() {
        let x = material(120.0, 6);
        let y: Vec<f32> = x.iter().map(|v| v * 4.0).collect();
        let m = run(x, y, &Edit::new(0.0)).unwrap();
        assert!((m.fx.gain_db - 12.0).abs() < 0.3 && !m.fx.drc, "{m:?}");
        assert!(m.peak_db > 3.0 && m.over_share > 0.0, "{m:?}");
        assert!((m.peak_db - m.second_peak_db).abs() < 0.8, "{m:?}");
        assert!(describe(&m).contains("can clip"), "{}", describe(&m));
        let quiet = material(120.0, 6);
        let y: Vec<f32> = quiet.iter().map(|v| v * 0.5).collect();
        let m = run(quiet, y, &Edit::new(0.0)).unwrap();
        assert!(m.peak_db < 0.0 && m.over_share == 0.0 && !describe(&m).contains("clip"), "{m:?}");
    }

    /// Level in dB of the mean square of `x`.
    fn ms_db(x: &[f32]) -> f64 {
        10.0 * (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).log10()
    }

    #[test]
    fn k_weight_matches_the_standard() {
        // Impulse response -> coefficients: run the two stages on an impulse and compare the first samples.
        let mut imp = vec![0f32; 4];
        imp[0] = 1.0;
        let y = k_weight(&imp, 48_000);
        // Stage 1 alone: b0 = 1.53512485958697; the high-pass's first output sample is the same b0.
        assert!((y[0] as f64 - 1.53512485958697).abs() < 1e-6, "{y:?}");
        // Check the coefficients through a step-free recursion: compute the reference cascade directly.
        let sb = [1.53512485958697, -2.69169618940638, 1.19839281085285];
        let sa = [-1.69065929318241, 0.73248077421585];
        let ha = [-1.99004745483398, 0.99007225036621];
        let mut x = vec![0f32; 64];
        x[0] = 1.0;
        let first = biquad(&x, sb, sa);
        let want = biquad(&first, [1.0, -2.0, 1.0], ha);
        let got = k_weight(&x, 48_000);
        for (g, w) in got.iter().zip(&want) {
            assert!((g - w).abs() < 1e-6, "{g} {w}");
        }
        // A 997 Hz sine of amplitude 1: -3.01 dB plus the weighting's 0.69 dB.
        let sine: Vec<f32> = (0..48_000).map(|i| (2.0 * std::f64::consts::PI * 997.0 * i as f64 / 48_000.0).sin() as f32).collect();
        let w = k_weight(&sine, 48_000);
        let l = ms_db(&w[24_000..]);
        assert!((l - (-3.01 + 0.69)).abs() < 0.05, "{l}");
    }

    #[test]
    fn bass_in_one_track_hardly_matters() {
        let x = material(120.0, 7);
        let y: Vec<f32> = x.iter().map(|v| v * 0.5).collect();
        let plain = run(x.clone(), y.clone(), &Edit::new(0.0)).unwrap();
        let hum: Vec<f32> = x.iter().enumerate().map(|(i, v)| v + 0.05 * (2.0 * std::f32::consts::PI * 20.0 * i as f32 / RATE as f32).sin()).collect();
        let m = run(hum, y, &Edit::new(0.0)).unwrap();
        assert!((m.fx.gain_db - plain.fx.gain_db).abs() < 0.3, "{m:?} {plain:?}");
        assert!((m.loss_before - plain.loss_before).abs() < 0.5, "{m:?} {plain:?}");
    }

    #[test]
    fn the_gain_correction_helps() {
        let x = material(120.0, 2);
        let fx = OriginalFx { drc: true, threshold_db: -30.0, ratio: 4.0, gain_db: -5.0, ..OriginalFx::default() };
        let y = compress(&x, &fx);
        let (m, _, c) = search(&Mem(x), &Mem(y), &Edit::new(0.0), StretchMode::Untouched, 1.0, &AtomicBool::new(false)).unwrap();
        assert!(m.fx.drc, "{m:?}");
        assert!(m.loss_exact <= c.loss_before + 1e-9, "{m:?} {c:?}");
        assert!(c.median_left.abs() <= 0.06, "{m:?} {c:?}");
        assert_eq!(m.loss_after, m.loss_exact);
    }

    #[test]
    fn too_short_is_an_error() {
        let x = material(3.0, 4);
        let e = run(x.clone(), x, &Edit::new(0.0)).unwrap_err();
        assert_eq!(e, NOT_ENOUGH);
    }

    #[test]
    fn gaps_are_not_measured() {
        let x = material(120.0, 5);
        // Gap 20 s .. 23 s: segment 1 reads the second track 3 s earlier.
        let edit = Edit {
            cuts: vec![20.0],
            resume: vec![20.0],
            head: None,
            tail: None,
            offsets: vec![0.0, -3.0],
            gaps: vec![GapFill { mode: GapMode::Silence, fade: 0.0, crossfade: 0.2, repeat_crossfade: 0.01, repeats: 1 }],
            original_fx: OriginalFx::default(),
            pitch_cents: 0.0,
        };
        let cut = |x: &[f32]| -> Vec<f32> {
            let (a, b) = (20 * RATE as usize, 23 * RATE as usize);
            x[..a].iter().chain(&x[b..]).map(|v| v * 0.5).collect()
        };
        let second = cut(&x);
        let plain = run(x.clone(), second.clone(), &edit).unwrap();
        let mut loud = x;
        for v in &mut loud[20 * RATE as usize..23 * RATE as usize] {
            *v = (*v * 100.0).clamp(-1.0, 1.0);
        }
        let with_loud = run(loud, second, &edit).unwrap();
        assert_eq!(plain, with_loud);
        assert!((plain.fx.gain_db + 6.0).abs() < 0.3, "{plain:?}");
    }

    #[test]
    fn usable_ranges_leave_out_gaps() {
        let edit = Edit {
            cuts: vec![20.0],
            resume: vec![20.0],
            head: None,
            tail: None,
            offsets: vec![0.0, -3.0],
            gaps: vec![GapFill { mode: GapMode::Silence, fade: 0.0, crossfade: 0.2, repeat_crossfade: 0.01, repeats: 1 }],
            original_fx: OriginalFx::default(),
            pitch_cents: 0.0,
        };
        let r = usable_ranges(&edit, StretchMode::Untouched, 1.0, 100.0, 100.0);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!((r[0].1 - 20.0).abs() < 1e-9 && (r[1].0 - 23.0).abs() < 1e-9, "{r:?}");
    }

    #[test]
    fn usable_ranges_ignore_removed_audio() {
        let silence = GapFill { mode: GapMode::Silence, fade: 0.0, ..GapFill::default() };
        let base = || Edit {
            cuts: vec![20.0, 40.0],
            resume: vec![20.0, 40.0],
            head: None,
            tail: None,
            offsets: vec![0.0; 3],
            gaps: vec![silence; 2],
            original_fx: OriginalFx::default(),
            pitch_cents: 0.0,
        };
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // The middle segment deleted, a gap of 20 s: neither it nor the gap is used.
        let mut e = base();
        e.delete_segment(1, false, 100.0).unwrap();
        let r = usable_ranges(&e, StretchMode::Untouched, 1.0, 100.0, 100.0);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!(near(r[0].0, 0.0) && near(r[0].1, 20.0) && near(r[1].0, 40.0) && near(r[1].1, 100.0), "{r:?}");
        assert_eq!((r[0].2, r[1].2), (0, 1));
        // Closed: the pieces meet at 20 s in a plain cut, so both are usable up to it.
        let mut e = base();
        e.delete_segment(1, true, 100.0).unwrap();
        let r = usable_ranges(&e, StretchMode::Untouched, 1.0, 100.0, 100.0);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!(near(r[0].1, 20.0) && near(r[1].0, 20.0), "{r:?}");
        // The first one deleted: nothing before the head (and its fade in).
        let mut e = base();
        e.delete_segment(0, false, 100.0).unwrap();
        let r = usable_ranges(&e, StretchMode::Untouched, 1.0, 100.0, 100.0);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!(near(r[0].0, 20.005) && near(r[0].1, 40.0) && near(r[1].0, 40.0) && near(r[1].1, 100.0), "{r:?}");
        // The last one deleted: nothing after the tail.
        let mut e = base();
        e.delete_segment(2, false, 100.0).unwrap();
        let r = usable_ranges(&e, StretchMode::Untouched, 1.0, 100.0, 100.0);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!(near(r[0].0, 0.0) && near(r[0].1, 20.0) && near(r[1].0, 20.0) && near(r[1].1, 40.0 - 0.005), "{r:?}");
    }

    /// The real files: test/eng.ec3 is the original, test/hun.ac3 the second track.
    #[test]
    #[ignore]
    fn real_files() {
        use crate::{ffmpeg, source};
        use std::time::{Duration, Instant};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
        let Some(tools) = ffmpeg::locate(crate::config::ToolsMode::Auto, "", "") else { return println!("skipped: no ffmpeg") };
        let (a, b) = (dir.join("eng.ec3"), dir.join("hun.ac3"));
        if !a.exists() || !b.exists() {
            return println!("skipped: test files missing");
        }
        let ctx = eframe::egui::Context::default();
        let sa = ffmpeg::probe(&tools, &a).expect("probe").into_iter().next().unwrap();
        let sb = ffmpeg::probe(&tools, &b).expect("probe").into_iter().next().unwrap();
        let matched = (sa.channels != sb.channels && sa.channels != 0 && sb.channels != 0).then(|| source::MatchTo {
            channels: sb.channels,
            layout: sb.layout.clone(),
            downmix: crate::export::FillDownmix::Ffmpeg,
        });
        let o = source::start_upfront(&tools, &a, &sa, matched, &ctx);
        let s = source::start_upfront(&tools, &b, &sb, None, &ctx);
        let wait = Instant::now();
        while !(o.progress.is_finished() && s.progress.is_finished()) {
            assert!(wait.elapsed() < Duration::from_secs(600), "decode timeout");
            std::thread::sleep(Duration::from_millis(100));
        }
        let ratio = (24000.0 / 1001.0) / 25.0;
        let edit = Edit::new(0.0);
        for (name, mode) in [("Resample", StretchMode::Resample), ("Untouched", StretchMode::Untouched)] {
            let start = Instant::now();
            let r = search(o.as_ref(), s.as_ref(), &edit, mode, ratio, &AtomicBool::new(false));
            let took = start.elapsed();
            match r {
                Ok((m, tried, _)) => {
                    println!("{name}: {} | {took:.2?}\n  {m:?}", describe(&m));
                    let best = tried.iter().map(|c| c.loss).fold(f64::MAX, f64::min);
                    let mut near: Vec<_> = tried.iter().filter(|c| c.loss <= best + 0.5).collect();
                    near.sort_by(|a, b| a.reduction.total_cmp(&b.reduction));
                    println!("  best loss {best:.3}; picked {:.1} dB {:.1}:1; near-best candidates by mean reduction:", m.fx.threshold_db, m.fx.ratio);
                    println!("  {:>7} {:>6} {:>7} {:>6} {:>9}", "thr", "ratio", "gain", "loss", "mean red");
                    for c in near.iter().take(14) {
                        println!("  {:>7.1} {:>6.2} {:>7.1} {:>6.3} {:>9.2}", c.threshold, c.ratio, c.gain, c.loss, c.reduction);
                    }
                }
                Err(e) => println!("{name}: error {e} | {took:.2?}"),
            }
        }
    }
}
