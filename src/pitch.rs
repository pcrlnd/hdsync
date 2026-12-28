//! The pitch setting of the second track (`Edit::pitch_cents`): the conversions between cents, factors and
//! percentages, and the estimate of the pitch difference between the two tracks around one place ("Match pitch").
//!
//! The estimate cuts the range into overlapping frames that cover the same moment in both tracks and compares
//! their spectra on a logarithmic frequency axis (1 cent per bin): a change of pitch is a shift of the whole
//! spectrum on that axis. The envelope of each spectrum is removed so the harmonic structure (the pitch of the notes
//! and voices) decides, the two are cross-correlated frame by frame and the curves are averaged: music and effects
//! the tracks share add up, different voices do not.

use crate::config::StretchMode;
use crate::i18n::{tr, trf};
use crate::playback::read_resampled_part;
use crate::render::{Tracks, View};
use realfft::RealFftPlanner;

/// Largest pitch shift of the setting, in cents, in each direction (one octave).
pub const LIMIT_CENTS: f64 = 1200.0;
/// Largest difference the estimate looks for, in cents, in each direction.
const MAX_SHIFT: i64 = 500;
/// Lowest frequency compared, Hz.
const FMIN: f64 = 80.0;
/// Highest frequency compared, Hz (less when a track's rate is low).
const FMAX: f64 = 8000.0;
/// Length of an FFT frame, seconds (the nearest power of two samples is used).
const FRAME_SECONDS: f64 = 0.34;
/// Shortest FFT frame, samples (a shorter range is refused).
const MIN_FRAME: usize = 2048;
/// Most frames averaged per track (they are spread over the range).
const MAX_FRAMES: usize = 64;
/// Width of the moving average that is taken off the log spectrum, in cents (a third of an octave).
const ENVELOPE_CENTS: usize = 400;
/// The least prominence of the peak of the correlation curve (see `Found::prominence`) that counts as a result.
const MIN_PROMINENCE: f64 = 4.0;
/// The peak must beat the best value farther than this many cents away by at least this much.
const MIN_SEPARATION: f64 = 0.02;
/// Cents around the peak that do not count as "another" peak.
const SEPARATION: i64 = 25;
/// The log spectrum (minus its envelope) is not taken lower than this (natural log units below the envelope), so
/// the empty gaps between harmonics do not dominate.
const CLIP: f64 = 3.0;
/// Quieter than this (RMS, full scale = 1) counts as silence.
const SILENCE_RMS: f32 = 1e-4;
/// Half the width of the window of the parabola fitted around the best shift, in cents.
const FIT_HALF: i64 = 3;

/// The factor a pitch shift of `cents` multiplies the frequencies by.
pub fn factor(cents: f64) -> f64 {
    (cents / 1200.0).exp2()
}

/// `cents` limited to the range of the setting (a value that is not a number counts as 0).
pub fn clamp_cents(cents: f64) -> f64 {
    if cents.is_finite() { cents.clamp(-LIMIT_CENTS, LIMIT_CENTS) } else { 0.0 }
}

/// How many percent higher (negative: lower) a shift of `cents` makes the frequencies.
pub fn percent(cents: f64) -> f64 {
    (factor(cents) - 1.0) * 100.0
}

/// The shift in cents that makes the frequencies `percent` percent higher (the inverse of [`percent`]), limited to
/// the range of the setting.
pub fn cents_from_percent(percent: f64) -> f64 {
    let f = 1.0 + percent / 100.0;
    if f > 0.0 { clamp_cents(1200.0 * f.log2()) } else { -LIMIT_CENTS }
}

/// The shift in cents that makes the second track `percent` percent higher than at its own frame rate, when
/// Resample's `ratio` already multiplies its frequencies (the inverse of the second percentage of [`button_text`]).
pub fn cents_from_total_percent(percent: f64, ratio: f64) -> f64 {
    let f = (1.0 + percent / 100.0) / ratio;
    if f > 0.0 && f.is_finite() { clamp_cents(1200.0 * f.log2()) } else { -LIMIT_CENTS }
}

/// How many percent higher the second track sounds than at its own frame rate, in Resample mode (`ratio` x pitch).
pub fn total_percent(cents: f64, ratio: f64) -> f64 {
    (ratio * factor(cents) - 1.0) * 100.0
}

/// The text of the pitch button: the sox value in cents and the percentage compared to the resampled sound, in
/// Resample mode also, in parentheses, the percentage compared to the second track at its own frame rate.
pub fn button_text(mode: StretchMode, cents: f64, ratio: f64) -> String {
    let base = trf!("Pitch: {cents} / {percent}%", cents = format!("{cents:+.2}"), percent = format!("{:+.2}", percent(cents)));
    if mode == StretchMode::Resample { format!("{base} ({:+.2}%)", total_percent(cents, ratio)) } else { base }
}

/// Whether the second track is about back at its original pitch in Resample mode (within 0.1% of the second track at
/// its own frame rate), which is what Time-stretch does, so the popup suggests it.
pub fn suggests_time_stretch(mode: StretchMode, cents: f64, ratio: f64) -> bool {
    mode == StretchMode::Resample && total_percent(cents, ratio).abs() <= 0.1 + 1e-9
}

/// The hover text of the pitch button (`fps_out` is the frame rate the resampled sound is at).
pub fn hover_text(mode: StretchMode, cents: f64, ratio: f64, fps_in: &str, fps_out: &str) -> String {
    let (fps_in, fps_out) = (fps_in.trim(), fps_out.trim());
    match mode {
        StretchMode::Resample => trf!(
            "sox pitch {cents} cents: {percent}% compared to the resampled sound ({fps_out} fps), {total}% compared to the second track at {fps_in} fps",
            cents = format!("{cents:+.2}"),
            percent = format!("{:+.2}", percent(cents)),
            fps_out,
            total = format!("{:+.2}", total_percent(cents, ratio)),
            fps_in,
        ),
        StretchMode::Untouched => trf!(
            "sox pitch {cents} cents: {percent}% compared to the second track",
            cents = format!("{cents:+.2}"),
            percent = format!("{:+.2}", percent(cents)),
        ),
        StretchMode::TimeStretch => tr("Time-stretch keeps the pitch; the pitch setting is used in Resample and Untouched mode").to_owned(),
    }
}

/// The cents of the setting that are applied in `mode`: Time-stretch keeps the pitch, so it uses none.
pub fn applied_cents(mode: StretchMode, cents: f64) -> f64 {
    if mode == StretchMode::TimeStretch { 0.0 } else { cents }
}

/// The factor the pitch setting multiplies the second track's frequencies by in `mode` (1 when it is not applied).
pub fn applied_factor(mode: StretchMode, cents: f64) -> f64 {
    factor(applied_cents(mode, cents))
}

/// What the estimate found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Found {
    /// The shift to apply to the second track so its pitch matches the original (positive: raise it).
    pub cents: f64,
    /// Normalized correlation of the two spectra at that shift (0 to 1), averaged over the frames.
    pub correlation: f64,
    /// How far the peak stands out of the correlation curve, in robust standard deviations (median and MAD).
    pub prominence: f64,
    /// The peak minus the best value of the curve farther than [`SEPARATION`] cents from it.
    pub separation: f64,
}

impl Found {
    /// Whether the peak is clear enough to trust.
    pub fn is_clear(&self) -> bool {
        self.prominence >= MIN_PROMINENCE && self.separation >= MIN_SEPARATION
    }
}

/// The length of an FFT frame for a track at `rate` when the range is `span` seconds long: the power of two nearest
/// to [`FRAME_SECONDS`], halved as often as needed to fit in the range. `None` when it would be too short.
fn frame_len(rate: u32, span: f64) -> Option<usize> {
    let wanted = (rate as f64 * FRAME_SECONDS).log2().round().max(1.0) as u32;
    let mut n = 1usize << wanted.min(15);
    while n > MIN_FRAME && n as f64 > span * rate as f64 {
        n /= 2;
    }
    (n >= MIN_FRAME && n as f64 <= span * rate as f64 + 0.5).then_some(n)
}

/// The FFT lengths of the two tracks and the start times of the frames, seconds from the start of the range of
/// `span` seconds, spread evenly over it and overlapping by three quarters (a frame lasts as long as the longer of
/// the two lengths). Frame `i` of the original and of the second track cover the same moment.
pub fn frame_plan(rates: [u32; 2], span: f64) -> Result<([usize; 2], Vec<f64>), String> {
    let too_short = || tr("The range is too short to measure the pitch; zoom out").to_owned();
    let lens = [frame_len(rates[0], span).ok_or_else(too_short)?, frame_len(rates[1], span).ok_or_else(too_short)?];
    let dur = (0..2).map(|i| lens[i] as f64 / rates[i] as f64).fold(0.0, f64::max);
    let room = (span - dur).max(0.0);
    let count = ((room / (dur / 4.0)).floor() as usize + 1).clamp(1, MAX_FRAMES);
    let starts = (0..count).map(|i| if count == 1 { room / 2.0 } else { room * i as f64 / (count - 1) as f64 }).collect();
    Ok((lens, starts))
}

/// Turns frames into envelope-free log spectra on the shared log axis (see the module documentation).
struct Analyzer {
    fft: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    hann: Vec<f32>,
    rate: u32,
    bins: usize,
}

impl Analyzer {
    /// For frames of `n` samples at `rate`; `bins` is the length of the log axis.
    fn new(rate: u32, n: usize, bins: usize) -> Self {
        let hann = (0..n).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos()).collect();
        Self { fft: RealFftPlanner::<f32>::new().plan_fft_forward(n), hann, rate, bins }
    }

    /// The log power spectrum of `frame` (Hann window) at `FMIN * 2^(k / 1200)` Hz for `k` in `0..bins` (linear
    /// interpolation between FFT bins), minus its moving average and limited at [`CLIP`] below zero.
    fn profile(&self, frame: &[f32]) -> Vec<f64> {
        let n = self.hann.len();
        let (mut input, mut spec) = (self.fft.make_input_vec(), self.fft.make_output_vec());
        for (i, o) in input.iter_mut().enumerate() {
            *o = frame.get(i).copied().unwrap_or(0.0) * self.hann[i];
        }
        let _ = self.fft.process(&mut input, &mut spec);
        let power: Vec<f64> = spec.iter().map(|c| (c.re * c.re + c.im * c.im) as f64).collect();
        let floor = power.iter().copied().fold(0.0, f64::max) * 1e-9 + 1e-30;
        let bin_hz = self.rate as f64 / n as f64;
        let log: Vec<f64> = (0..self.bins)
            .map(|k| {
                let x = FMIN * (k as f64 / 1200.0).exp2() / bin_hz;
                let i = (x.floor() as usize).min(power.len() - 2);
                let t = (x - i as f64).clamp(0.0, 1.0);
                (power[i] * (1.0 - t) + power[i + 1] * t + floor).ln()
            })
            .collect();
        remove_envelope(&log).into_iter().map(|v| v.max(-CLIP)).collect()
    }
}

/// `v` minus its moving average over [`ENVELOPE_CENTS`] (a shorter window at the ends), so the fine structure remains.
fn remove_envelope(v: &[f64]) -> Vec<f64> {
    let mut prefix = vec![0f64; v.len() + 1];
    for (i, x) in v.iter().enumerate() {
        prefix[i + 1] = prefix[i] + x;
    }
    let half = ENVELOPE_CENTS / 2;
    (0..v.len())
        .map(|i| {
            let (lo, hi) = (i.saturating_sub(half), (i + half + 1).min(v.len()));
            v[i] - (prefix[hi] - prefix[lo]) / (hi - lo) as f64
        })
        .collect()
}

/// Normalized correlation of `a[k]` and `b[k + s]` over the part where both exist.
fn correlation_at(a: &[f64], b: &[f64], squares: (&[f64], &[f64]), s: i64) -> f64 {
    let (lo, hi) = ((-s).max(0) as usize, (a.len() as i64).min(b.len() as i64 - s).max(0) as usize);
    if hi <= lo {
        return 0.0;
    }
    let off = |k: usize| (k as i64 + s) as usize;
    let dot: f64 = (lo..hi).map(|k| a[k] * b[off(k)]).sum();
    let ea = squares.0[hi] - squares.0[lo];
    let eb = squares.1[off(hi)] - squares.1[off(lo)];
    if ea <= 0.0 || eb <= 0.0 { 0.0 } else { dot / (ea * eb).sqrt() }
}

/// Running sums of the squares of `v` (`result[i]` is the sum of the first `i`).
fn prefix_squares(v: &[f64]) -> Vec<f64> {
    let mut out = vec![0f64; v.len() + 1];
    for (i, x) in v.iter().enumerate() {
        out[i + 1] = out[i] + x * x;
    }
    out
}

/// The correlation of two profiles at every shift `s` in `-MAX_SHIFT..=MAX_SHIFT` (`b[k + s]` against `a[k]`).
fn correlation_curve(a: &[f64], b: &[f64]) -> Vec<f64> {
    let (sa, sb) = (prefix_squares(a), prefix_squares(b));
    (-MAX_SHIFT..=MAX_SHIFT).map(|s| correlation_at(a, b, (&sa, &sb), s)).collect()
}

/// The peak of the correlation curve `corr` (averaged over the frames) and how clearly it stands out.
fn judge(corr: &[f64]) -> Found {
    let best = (0..corr.len()).max_by(|&i, &j| corr[i].total_cmp(&corr[j])).unwrap_or(0);
    let peak = corr[best];
    let mut sorted = corr.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = sorted[sorted.len() / 2];
    let mut dev: Vec<f64> = corr.iter().map(|c| (c - median).abs()).collect();
    dev.sort_by(|a, b| a.total_cmp(b));
    let mad = (dev[dev.len() / 2] * 1.4826).max(1e-9);
    let second = (0..corr.len()).filter(|&i| (i as i64 - best as i64).abs() > SEPARATION).map(|i| corr[i]).fold(f64::MIN, f64::max);
    Found {
        cents: -(parabola_peak(corr, best) - MAX_SHIFT as f64),
        correlation: peak,
        prominence: (peak - median) / mad,
        separation: peak - second,
    }
}

/// The position (index, fractional) of the top of a parabola fitted by least squares to `corr` within
/// [`FIT_HALF`] of the index `best` of its largest value.
fn parabola_peak(corr: &[f64], best: usize) -> f64 {
    let (lo, hi) = (best.saturating_sub(FIT_HALF as usize), (best + FIT_HALF as usize).min(corr.len() - 1));
    if hi - lo < 2 {
        return best as f64;
    }
    // Fit y = c0 + c1 x + c2 x^2 around the centre of the window (normal equations).
    let centre = (lo + hi) as f64 / 2.0;
    let (mut s, mut sums) = ([0f64; 5], [0f64; 3]);
    for i in lo..=hi {
        let x = i as f64 - centre;
        let mut p = 1.0;
        for (k, v) in s.iter_mut().enumerate() {
            *v += p;
            if k < 3 {
                sums[k] += p * corr[i];
            }
            p *= x;
        }
    }
    let m = [[s[0], s[1], s[2]], [s[1], s[2], s[3]], [s[2], s[3], s[4]]];
    let Some(c) = solve3(m, sums) else { return best as f64 };
    if c[2] >= 0.0 {
        return best as f64;
    }
    (centre - c[1] / (2.0 * c[2])).clamp(lo as f64, hi as f64)
}

/// Solves the 3x3 system `m x = y` (Cramer's rule); `None` when it has no unique solution.
fn solve3(m: [[f64; 3]; 3], y: [f64; 3]) -> Option<[f64; 3]> {
    let det = |a: [[f64; 3]; 3]| {
        a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0]) + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
    };
    let d = det(m);
    if d.abs() < 1e-12 {
        return None;
    }
    let mut out = [0f64; 3];
    for (c, o) in out.iter_mut().enumerate() {
        let mut t = m;
        for r in 0..3 {
            t[r][c] = y[r];
        }
        *o = det(t) / d;
    }
    Some(out)
}

/// Measures the pitch difference without judging it: the second track's frame `i` against the original's frame `i`
/// (both cover the same moment, so the shared music and effects line up while different voices do not), the
/// correlation curves of all pairs averaged. Fails when a track is silent.
fn measure(frames: [&[Vec<f32>]; 2], rates: [u32; 2], lens: [usize; 2]) -> Result<Found, String> {
    let top = FMAX.min(rates[0] as f64 / 2.0).min(rates[1] as f64 / 2.0);
    let bins = (1200.0 * (top / FMIN).log2()).floor() as usize;
    if bins < 2 * MAX_SHIFT as usize {
        return Err(tr("The sample rates are too low to measure the pitch").into());
    }
    let rms = |f: &[f32]| (f.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>() / f.len().max(1) as f64).sqrt();
    let silent = [tr("The original is silent here; try a place with music"), tr("The second track is silent here; try a place with music")];
    for (i, message) in silent.into_iter().enumerate() {
        let all: Vec<f32> = frames[i].iter().flatten().copied().collect();
        if rms(&all) < SILENCE_RMS as f64 {
            return Err(message.into());
        }
    }
    let an = [Analyzer::new(rates[0], lens[0], bins), Analyzer::new(rates[1], lens[1], bins)];
    let (mut sum, mut used) = (vec![0f64; 2 * MAX_SHIFT as usize + 1], 0usize);
    for (fa, fb) in frames[0].iter().zip(frames[1]) {
        if rms(fa) < SILENCE_RMS as f64 || rms(fb) < SILENCE_RMS as f64 {
            continue;
        }
        let curve = correlation_curve(&an[0].profile(fa), &an[1].profile(fb));
        sum.iter_mut().zip(&curve).for_each(|(s, c)| *s += c);
        used += 1;
    }
    if used == 0 {
        return Err(tr("No moment where both tracks are audible here; try a place with music").into());
    }
    sum.iter_mut().for_each(|s| *s /= used as f64);
    Ok(judge(&sum))
}

/// Estimates how much to shift the pitch of the second track (`frames[1]`, `rates[1]`) so it matches the original
/// (`frames[0]`, `rates[0]`). Each track's frames are `lens[i]` samples long (see [`frame_plan`]) and frame `i` of
/// both cover the same moment. Fails when a track is silent or the peak does not stand out clearly.
pub fn estimate(frames: [&[Vec<f32>]; 2], rates: [u32; 2], lens: [usize; 2]) -> Result<Found, String> {
    let found = measure(frames, rates, lens)?;
    if found.is_clear() { Ok(found) } else { Err(tr("No clear pitch difference found here: search the delay first (S), or try a place with music").into()) }
}

/// The frames of both tracks around timeline time `center` over `span` seconds, as heard without the pitch setting
/// (see [`run`]): their FFT lengths, rates and frames.
fn read_frames(tracks: &Tracks, view: &View, center: f64, span: f64) -> Result<([usize; 2], [u32; 2], [Vec<Vec<f32>>; 2]), String> {
    let (Some(orig), Some(second)) = (&tracks[0], &tracks[1]) else {
        return Err(tr("Open two tracks first").into());
    };
    if view.mode == StretchMode::TimeStretch {
        return Err(tr("Pitch is not used in Time-stretch mode").into());
    }
    let rates = [orig.rate(), second.rate()];
    let (lens, starts) = frame_plan(rates, span)?;
    let speed = if view.mode == StretchMode::Resample { view.ratio } else { 1.0 };
    let begin = center - span / 2.0;
    let offset = view.edit.offsets[0];
    let read = |track: usize| -> Vec<Vec<f32>> {
        starts
            .iter()
            .map(|s| {
                let t = begin + s;
                let (src, from, speed) = if track == 0 { (orig, t, 1.0) } else { (second, view.source_time(1, t, offset), speed) };
                read_resampled_part(src.as_ref(), from, speed, 0..lens[track], rates[track])
            })
            .collect()
    };
    Ok((lens, rates, [read(0), read(1)]))
}

/// Measures the pitch difference of the two tracks around timeline time `center`, over `span` seconds, as heard
/// without the pitch setting: the original as it is, the second track through `view`'s delay of its first segment
/// (`edit.offsets[0]`) and the speed of its mode.
pub fn run(tracks: &Tracks, view: &View, center: f64, span: f64) -> Result<Found, String> {
    let (lens, rates, frames) = read_frames(tracks, view, center, span)?;
    estimate([&frames[0], &frames[1]], rates, lens)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test signal at time `t`: three notes in turn (each with 12 harmonics falling off, wandering in level) and
    /// some noise. The same function sampled at a different speed is the same music at another pitch.
    fn music(t: f64, noise_seed: u64) -> f32 {
        const NOTES: [f64; 3] = [196.0, 233.0, 311.0];
        let mut v = 0.0;
        for (i, f0) in NOTES.iter().enumerate() {
            let on = 0.5 + 0.5 * (t * (0.9 + 0.3 * i as f64) + i as f64).sin();
            for h in 1..=12 {
                let ph = (i * 7 + h) as f64;
                v += on * (std::f64::consts::TAU * f0 * h as f64 * t + ph).sin() / (h as f64).powf(1.2);
            }
        }
        // Deterministic noise from the sample time.
        let bits = (t * 1e6).round() as u64 ^ noise_seed;
        let h = bits.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
        (v * 0.08 + (h as f64 / (1u64 << 24) as f64 - 0.5) * 0.02) as f32
    }

    /// `seconds` of the music at `rate`, played at `speed` (the pitch is multiplied by `speed`).
    fn signal(rate: u32, seconds: f64, speed: f64, seed: u64) -> Vec<f32> {
        (0..(seconds * rate as f64) as usize).map(|i| music(i as f64 / rate as f64 * speed, seed + i as u64 % 3)).collect()
    }

    fn frames_of(x: &[f32], rate: u32, n: usize, span: f64) -> Vec<Vec<f32>> {
        let (_, starts) = frame_plan([rate, rate], span).unwrap();
        starts.iter().map(|s| x[(s * rate as f64) as usize..][..n].to_vec()).collect()
    }

    fn estimate_for(rate_a: u32, speed_a: f64, rate_b: u32, speed_b: f64) -> Result<Found, String> {
        let span = 6.0;
        let (a, b) = (signal(rate_a, span, speed_a, 1), signal(rate_b, span, speed_b, 2));
        let (lens, _) = frame_plan([rate_a, rate_b], span).unwrap();
        estimate([&frames_of(&a, rate_a, lens[0], span), &frames_of(&b, rate_b, lens[1], span)], [rate_a, rate_b], lens)
    }

    fn cents(f: f64) -> f64 {
        1200.0 * f.log2()
    }

    #[test]
    fn conversions_round_trip() {
        assert_eq!(factor(0.0), 1.0);
        assert!((factor(1200.0) - 2.0).abs() < 1e-12);
        assert!((percent(71.67) - 4.2267).abs() < 1e-3);
        for c in [-300.0, -71.67, 0.0, 12.5, 700.0] {
            assert!((cents_from_percent(percent(c)) - c).abs() < 1e-9, "{c}");
        }
        assert_eq!(cents_from_percent(-100.0), -LIMIT_CENTS);
        assert_eq!(cents_from_percent(1000.0), LIMIT_CENTS);
        assert_eq!(clamp_cents(5000.0), LIMIT_CENTS);
        assert_eq!(clamp_cents(f64::NAN), 0.0);
        assert_eq!(applied_cents(StretchMode::TimeStretch, 50.0), 0.0);
        assert_eq!(applied_cents(StretchMode::Resample, 50.0), 50.0);
        assert_eq!(applied_factor(StretchMode::Untouched, 0.0), 1.0);
    }

    #[test]
    fn button_and_hover_texts() {
        let ratio = (24000.0 / 1001.0) / 25.0;
        let cents = 1200.0 * (25.0 / (24000.0 / 1001.0f64)).log2();
        assert_eq!(button_text(StretchMode::Untouched, 71.67, ratio), "Pitch: +71.67 / +4.23%");
        assert_eq!(button_text(StretchMode::TimeStretch, -10.0, ratio), "Pitch: -10.00 / -0.58%");
        assert_eq!(button_text(StretchMode::Resample, cents, ratio), format!("Pitch: {cents:+.2} / +4.27% (+0.00%)"));
        assert_eq!(button_text(StretchMode::Resample, 0.0, ratio), "Pitch: +0.00 / +0.00% (-4.10%)");
        assert_eq!(
            hover_text(StretchMode::Resample, 71.67, 1.0, "25", " 23.976 "),
            "sox pitch +71.67 cents: +4.23% compared to the resampled sound (23.976 fps), +4.23% compared to the second track at 25 fps"
        );
        assert_eq!(hover_text(StretchMode::Untouched, 71.67, 1.0, "25", "24"), "sox pitch +71.67 cents: +4.23% compared to the second track");
        assert!(hover_text(StretchMode::TimeStretch, 0.0, 1.0, "25", "24").starts_with("Time-stretch keeps the pitch"));
    }

    #[test]
    fn time_stretch_is_suggested_near_the_original_pitch() {
        let ratio = 0.959041;
        let at = |pct: f64| cents_from_total_percent(pct, ratio);
        for pct in [0.0, 0.1, -0.1, 0.05] {
            assert!(suggests_time_stretch(StretchMode::Resample, at(pct), ratio), "{pct}");
        }
        for pct in [0.11, -0.11, 4.0, -4.1] {
            assert!(!suggests_time_stretch(StretchMode::Resample, at(pct), ratio), "{pct}");
        }
        // Without the pitch setting Resample is x ratio, 4% away from the original pitch.
        assert!(!suggests_time_stretch(StretchMode::Resample, 0.0, ratio));
        for mode in [StretchMode::Untouched, StretchMode::TimeStretch] {
            assert!(!suggests_time_stretch(mode, at(0.0), ratio));
        }
    }

    #[test]
    fn total_percent_round_trips() {
        let ratio = 0.959041;
        for c in [-300.0, -71.67, 0.0, 38.0, 900.0] {
            assert!((cents_from_total_percent(total_percent(c, ratio), ratio) - c).abs() < 1e-9, "{c}");
        }
        assert_eq!(cents_from_total_percent(-100.0, ratio), -LIMIT_CENTS);
    }

    #[test]
    fn frame_lengths() {
        assert_eq!(frame_len(48_000, 10.0), Some(16_384));
        assert_eq!(frame_len(44_100, 10.0), Some(16_384));
        assert_eq!(frame_len(16_000, 10.0), Some(4096));
        // A shorter range shrinks the frame; too short is refused.
        assert_eq!(frame_len(48_000, 0.3), Some(8192));
        assert_eq!(frame_len(48_000, 0.01), None);
        let (lens, starts) = frame_plan([48_000, 48_000], 10.0).unwrap();
        assert_eq!(lens, [16_384, 16_384]);
        assert_eq!(starts.len(), MAX_FRAMES);
        assert!(starts.iter().all(|s| *s >= 0.0 && s + 16_384.0 / 48_000.0 <= 10.0 + 1e-9));
        assert_eq!(frame_plan([48_000, 48_000], 0.35).unwrap().1.len(), 1);
        // 5.12 s (a search's range) at 48 kHz: frames overlap by three quarters.
        assert!((50..=MAX_FRAMES).contains(&frame_plan([48_000, 48_000], 5.12).unwrap().1.len()));
    }

    #[test]
    fn finds_known_pitch_differences() {
        // The second track plays at `speed_b` times the speed of the original: it is that many cents too high, so the
        // answer is minus that.
        let pal = 25.0 / 24000.0 * 1001.0;
        for (speed_b, rate_b) in [(pal, 48_000), (1.0 / pal, 48_000), (2f64.powf(38.0 / 1200.0), 48_000), (1.0, 48_000), (pal, 44_100), (0.97, 16_000)] {
            let want = -cents(speed_b);
            let got = estimate_for(48_000, 1.0, rate_b, speed_b).unwrap_or_else(|e| panic!("speed {speed_b}: {e}"));
            assert!((got.cents - want).abs() < 1.5, "speed {speed_b} at {rate_b}: want {want:.2}, got {:.2}", got.cents);
            assert!(got.correlation > 0.3, "{}", got.correlation);
        }
    }

    #[test]
    fn works_on_a_short_range() {
        let span = 1.0;
        let rate = 48_000;
        let (a, b) = (signal(rate, span, 1.0, 1), signal(rate, span, 1.02, 2));
        let (lens, _) = frame_plan([rate, rate], span).unwrap();
        let got = estimate([&frames_of(&a, rate, lens[0], span), &frames_of(&b, rate, lens[1], span)], [rate, rate], lens).unwrap();
        assert!((got.cents + cents(1.02)).abs() < 3.0, "{}", got.cents);
    }

    #[test]
    fn silence_and_noise_are_rejected() {
        let rate = 48_000;
        let span = 6.0;
        let music_a = signal(rate, span, 1.0, 1);
        let silent = vec![0f32; music_a.len()];
        let (lens, _) = frame_plan([rate, rate], span).unwrap();
        let frames = |x: &[f32]| frames_of(x, rate, lens[0], span);
        let err = estimate([&frames(&silent), &frames(&music_a)], [rate, rate], lens).unwrap_err();
        assert!(err.contains("silent"), "{err}");
        let err = estimate([&frames(&music_a), &frames(&silent)], [rate, rate], lens).unwrap_err();
        assert!(err.contains("silent"), "{err}");
        // Two different noises (white, from a small generator).
        let noise = |mut x: u64| -> Vec<f32> {
            (0..music_a.len())
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x >> 40) as f32 / (1u64 << 23) as f32 - 1.0
                })
                .map(|v| v * 0.1)
                .collect()
        };
        for (s1, s2) in [(88172645463325252u64, 1234567u64), (42, 99), (7, 8)] {
            let err = estimate([&frames(&noise(s1)), &frames(&noise(s2))], [rate, rate], lens).unwrap_err();
            assert!(err.contains("No clear pitch difference"), "{err}");
        }
        // Noise against music is rejected too.
        let err = estimate([&frames(&noise(5)), &frames(&music_a)], [rate, rate], lens).unwrap_err();
        assert!(err.contains("No clear pitch difference"), "{err}");
    }

    /// A mono signal in memory.
    struct Mem(Vec<f32>, u32);

    impl crate::source::SampleSource for Mem {
        fn id(&self) -> u64 {
            77
        }
        fn rate(&self) -> u32 {
            self.1
        }
        fn len(&self) -> Option<i64> {
            Some(self.0.len() as i64)
        }
        fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                *o = usize::try_from(start + i as i64).ok().and_then(|n| self.0.get(n)).copied().unwrap_or(0.0);
            }
            true
        }
        fn version(&self) -> u64 {
            0
        }
    }

    /// The unjudged measurement at `centre` (5.12 s range), for the statistics.
    fn measure_at(tracks: &Tracks, view: &View, centre: f64) -> Result<Found, String> {
        let (lens, rates, f) = read_frames(tracks, view, centre, 5.12)?;
        measure([&f[0], &f[1]], rates, lens)
    }

    fn median(v: &mut Vec<f64>) -> Option<f64> {
        v.sort_by(|a, b| a.total_cmp(b));
        (!v.is_empty()).then(|| v[v.len() / 2])
    }

    /// Runs the export's sox effects (from `sox_effects`) on `input` (mono 48 kHz WAV) and returns the f32 samples.
    fn sox_run(sox: &std::path::Path, input: &std::path::Path, dir: &std::path::Path, name: &str, effects: &[String]) -> Vec<f32> {
        let out = dir.join(name);
        let status = std::process::Command::new(sox)
            .args(["-V1"])
            .arg(input)
            .args(["-t", "raw", "-e", "floating-point", "-b", "32", "-L", "-r", "48000", "-c", "1"])
            .arg(&out)
            .args(effects)
            .status()
            .expect("sox runs");
        assert!(status.success());
        std::fs::read(&out).unwrap().chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// The real files: test/eng.ec3 is the original, test/hun.ac3 the second track (a PAL speed-up dub). Prints the
    /// pitch match at 8 places in Resample and Untouched mode, then checks the export's sox effects on 20 s of the dub.
    #[test]
    #[ignore]
    fn real_files() {
        use crate::config::{ColorScheme, Envelope};
        use crate::source::SampleSource;
        use crate::{ffmpeg, source};
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
        let Some(tools) = ffmpeg::locate(crate::config::ToolsMode::Auto, "", "") else { return println!("skipped: no ffmpeg") };
        let (a, b) = (dir.join("eng.ec3"), dir.join("hun.ac3"));
        if !a.exists() || !b.exists() {
            return println!("skipped: test files missing");
        }
        let ctx = eframe::egui::Context::default();
        let ratio = (24000.0 / 1001.0) / 25.0;
        let sa = ffmpeg::probe(&tools, &a).expect("probe").into_iter().next().unwrap();
        let sb = ffmpeg::probe(&tools, &b).expect("probe").into_iter().next().unwrap();
        let matched = (sa.channels != sb.channels && sa.channels != 0 && sb.channels != 0).then(|| source::MatchTo {
            channels: sb.channels,
            layout: sb.layout.clone(),
            downmix: crate::export::FillDownmix::Ffmpeg,
        });
        let o = source::start_upfront(&tools, &a, &sa, matched, &ctx);
        let wait = Instant::now();
        while !o.progress.is_finished() {
            assert!(wait.elapsed() < Duration::from_secs(600), "decode timeout");
            std::thread::sleep(Duration::from_millis(100));
        }
        let pal = 1200.0 * (23.976f64 / 25.0).log2();
        // hun.ac3 has the original's timing (Untouched lines it up) and a pitch 72 cents too high. The two PAL files
        // are it sped up by 25 / 23.976 in time, with the pitch raised (speed) or kept (tempo): Resample lines them up.
        let scenarios = [
            ("hun.ac3", StretchMode::Untouched, pal),
            ("hun_pal_tempo.wav", StretchMode::Resample, 0.0),
            ("hun_pal_speed.wav", StretchMode::Resample, pal),
        ];
        let mut counts = Vec::new();
        for (file, mode, want) in scenarios {
            let path = dir.join(file);
            if !path.exists() {
                println!("{file}: missing, skipped");
                continue;
            }
            let sb = ffmpeg::probe(&tools, &path).expect("probe").into_iter().next().unwrap();
            let s = source::start_upfront(&tools, &path, &sb, None, &ctx);
            let wait = Instant::now();
            while !s.progress.is_finished() {
                assert!(wait.elapsed() < Duration::from_secs(600), "decode timeout");
                std::thread::sleep(Duration::from_millis(100));
            }
            let tracks: Tracks = [Some(o.clone() as Arc<dyn SampleSource>), Some(s.clone() as Arc<dyn SampleSource>)];
            let len_s = |t: &Arc<dyn SampleSource>| t.len().unwrap_or(0) as f64 / t.rate() as f64;
            let film = len_s(tracks[0].as_ref().unwrap()).min(len_s(tracks[1].as_ref().unwrap()) / if mode == StretchMode::Resample { ratio } else { 1.0 });
            let mut view = View {
                pos: film / 2.0,
                edit: crate::cut::Edit::new(0.0),
                step: 0.010,
                mode,
                ratio,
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
            let cache = crate::spectrum::ColumnCache::default();
            for _ in 0..3 {
                let r = crate::search::run(&cache, &tracks, &view, 0.010, crate::search::WINDOW).unwrap();
                view.edit.offsets[0] += r.delta;
            }
            let (name, places) = (format!("{file} in {mode:?} mode"), 12);
            println!("{name}: film {film:.1} s, delay found by search {:.1} ms; expected {want:+.1} cents", -view.edit.offsets[0] * 1000.0);
            println!("  place, cents, correlation, prominence, separation, verdict, error");
            let (mut cents, mut ok, mut wrong, mut worst_ms) = (Vec::new(), 0, 0, 0.0f64);
            for k in 0..places {
                let centre = film * (0.05 + 0.90 * (k as f64 + 0.5) / places as f64);
                let t = Instant::now();
                let verdict = run(&tracks, &view, centre, 5.12);
                worst_ms = worst_ms.max(t.elapsed().as_secs_f64() * 1000.0);
                let f = match measure_at(&tracks, &view, centre) {
                    Ok(f) => f,
                    Err(e) => {
                        println!("  {centre:7.1} s: {e}");
                        continue;
                    }
                };
                let err = f.cents - want;
                let state = if verdict.is_ok() { "ACCEPTED" } else { "refused" };
                println!("  {centre:7.1} s: {:+8.2}  {:.3}  {:6.2}  {:.3}  {state}  err {err:+.2}", f.cents, f.correlation, f.prominence, f.separation);
                if verdict.is_ok() {
                    ok += 1;
                    cents.push(f.cents);
                    if err.abs() > 3.0 {
                        wrong += 1;
                    }
                }
            }
            println!("{name}: median {:?} cents from {ok} of {places} places, {wrong} off by more than 3 cents; slowest run {worst_ms:.0} ms", median(&mut cents));
            counts.push((name, ok, wrong));
        }

        // The export's sox effects on 20 s of the dub.
        let Some(sox) = tools.sox.clone() else { return println!("skipped sox check: no sox") };
        let tmp = std::env::temp_dir().join("hdsync_pitch_real");
        /// Removes the folder when the test ends, also when an assertion fails.
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(tmp.clone());
        std::fs::create_dir_all(&tmp).unwrap();
        let input = tmp.join("in.wav");
        let ok = ffmpeg::command(&tools.ffmpeg)
            .args(["-y", "-v", "error", "-ss", "600", "-t", "20", "-i"])
            .arg(&b)
            .args(["-vn", "-ac", "1", "-ar", "48000", "-c:a", "pcm_s16le"])
            .arg(&input)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "cannot cut the input");
        let dry = ffmpeg::command(&tools.ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(&input)
            .args(["-f", "f32le", "-"])
            .output()
            .unwrap()
            .stdout;
        let x: Vec<f32> = dry.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        println!("input: {} samples ({:.3} s)", x.len(), x.len() as f64 / 48000.0);
        let src = Mem(x.clone(), 48_000);
        for (name, mode, factor, cents) in [("Untouched -70", StretchMode::Untouched, 1.0, -70.0), ("Resample +30", StretchMode::Resample, ratio, 30.0)] {
            let effects = crate::export::sox_effects(mode, factor, cents);
            let y = sox_run(&sox, &input, &tmp, "out.raw", &effects);
            let speed = if mode == StretchMode::Resample { factor } else { 1.0 };
            let want_len = x.len() as f64 / speed;
            let diff_ms = (y.len() as f64 - want_len) / 48.0;
            // The input as the app hears it without the pitch, against the output.
            let span = 12.0;
            let (lens, starts) = frame_plan([48_000, 48_000], span).unwrap();
            let fa: Vec<Vec<f32>> = starts.iter().map(|t| read_resampled_part(&src, 4.0 + t, speed, 0..lens[0], 48_000)).collect();
            let fb: Vec<Vec<f32>> = starts.iter().map(|t| (0..lens[1]).map(|i| y.get(((4.0 + t) * 48_000.0) as usize + i).copied().unwrap_or(0.0)).collect()).collect();
            let found = estimate([&fa, &fb], [48_000, 48_000], lens);
            println!("{name}: sox {effects:?}: length {} (wanted {:.0}, off by {diff_ms:+.2} ms); pitch of the output vs the input: {found:?}, expected {:+.1} cents to undo", y.len(), want_len, -cents);
            assert!(diff_ms.abs() < 10.0, "{name}: length off by {diff_ms} ms");
        }
        for (name, ok, wrong) in &counts {
            assert!(*ok >= 6, "{name}: only {ok} of 12 places gave a result");
            assert_eq!(*wrong, 0, "{name}: {wrong} results are more than 3 cents off");
        }
    }
}
