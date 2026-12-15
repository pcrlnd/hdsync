//! Builds the overlaid spectrogram image on a background thread.

use crate::config::{ColorScheme, Envelope, StretchMode};
use crate::cut::Edit;
use crate::drc::GainEnvelope;
use crate::source::SampleSource;
use crate::spectrum::{self, Column, ColumnCache};
use crossbeam_channel::{Receiver, Sender};
use eframe::egui::{self, Color32, ColorImage};
use rayon::prelude::*;
use std::sync::Arc;

/// Lowest frequency on the logarithmic axis.
pub const LOG_FMIN: f64 = 40.0;
/// Envelope range in dB below full scale.
pub const ENV_RANGE_DB: f32 = 60.0;

/// Everything that decides what the picture looks like.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    /// Timeline position (seconds of the first track) at the centre line.
    pub pos: f64,
    /// The segments of the second track: segment `k` is read at `t + edit.offsets[k]`.
    pub edit: Edit,
    /// Seconds per column (one physical pixel).
    pub step: f64,
    pub mode: StretchMode,
    /// Output fps / input fps.
    pub ratio: f64,
    pub fmax: f64,
    pub log_freq: bool,
    pub window_ms: f32,
    pub brightness: f32,
    pub envelope: Envelope,
    /// Colours of the two tracks.
    pub scheme: ColorScheme,
    /// Colours of the custom scheme: original, overlap, second track.
    pub custom: [Color32; 3],
    /// Light theme: white background, tinted colours.
    pub light: bool,
    /// Low frequencies at the top of the spectrogram part.
    pub low_at_top: bool,
    /// Level meter bars grow downward from the top edge.
    pub meter_down: bool,
    /// Level meter bars show the linear amplitude instead of dB.
    pub meter_linear: bool,
    /// Pane order from top to bottom: 0 = spectrogram, 1 = level meter, 2 = waveform (hidden panes have 0 rows).
    pub pane_order: [usize; 3],
    /// Visible part of the frequency axis in normalised axis space (0 = low end, 1 = fmax).
    pub u_lo: f64,
    pub u_hi: f64,
    /// Which tracks the picture shows: a hidden track is drawn as if it were not loaded (spectrogram, level meter
    /// and waveform). The original's fills of gaps belong to the second track and follow it.
    pub shown: [bool; 2],
}

/// Source time of the second track shown at timeline time `t`, read with segment `offset`.
pub fn second_time(mode: StretchMode, ratio: f64, t: f64, offset: f64) -> f64 {
    match mode {
        StretchMode::Untouched => t + offset,
        _ => (t + offset) * ratio,
    }
}

/// The inverse of [`second_time`]: the timeline time that shows source time `s` of the second track.
pub fn timeline_time(mode: StretchMode, ratio: f64, s: f64, offset: f64) -> f64 {
    match mode {
        StretchMode::Untouched => s - offset,
        _ => s / ratio - offset,
    }
}

impl View {
    /// Source time of `track` shown at timeline time `t`, the second track read with `offset`.
    pub fn source_time(&self, track: usize, t: f64, offset: f64) -> f64 {
        if track == 0 {
            return t;
        }
        second_time(self.mode, self.ratio, t, offset)
    }

    /// How many source samples go into one FFT window, relative to its length: the factor the second track's
    /// pitch is moved by when heard (Resample's speed, and the pitch setting in Resample and Untouched mode).
    pub fn squeeze(&self, track: usize) -> f64 {
        if track != 1 {
            return 1.0;
        }
        let pitch = crate::pitch::applied_factor(self.mode, self.edit.pitch_cents);
        match self.mode {
            StretchMode::Resample => self.ratio * pitch,
            _ => pitch,
        }
    }

    /// Timeline time of column `c` out of `cols`.
    pub fn column_time(&self, c: usize, cols: usize) -> f64 {
        self.column_time_at(c as i64, cols)
    }

    /// Like [`Self::column_time`] for columns outside the picture (negative or past the last one).
    pub fn column_time_at(&self, c: i64, cols: usize) -> f64 {
        self.pos + (c as f64 - (cols / 2) as f64) * self.step
    }

    /// Frequency at a vertical position, 0 = top, 1 = bottom.
    pub fn freq_at(&self, v: f64) -> f64 {
        let s = if self.low_at_top { v } else { 1.0 - v };
        let u = self.u_lo + (self.u_hi - self.u_lo) * s;
        if self.log_freq {
            LOG_FMIN * (self.fmax / LOG_FMIN).powf(u)
        } else {
            self.fmax * u
        }
    }

    /// Inverse of [`Self::freq_at`].
    pub fn freq_to_v(&self, f: f64) -> f64 {
        let u = if self.log_freq {
            (f / LOG_FMIN).ln() / (self.fmax / LOG_FMIN).ln()
        } else {
            f / self.fmax
        };
        let s = (u - self.u_lo) / (self.u_hi - self.u_lo);
        if self.low_at_top { s } else { 1.0 - s }
    }
}

/// Extra columns rendered on each side of the visible `cols`: 10 % (rounded up), so a small scroll
/// shows picture instead of an empty strip. The wide picture never exceeds the GPU texture limit.
pub fn overscan_pad(cols: usize, max_side: usize) -> usize {
    let wanted = (cols as f64 * 0.10).ceil() as usize;
    wanted.min(max_side.saturating_sub(cols) / 2)
}

/// `pos` rounded to a whole multiple of `step`. Rendering from the snapped position gives the same
/// columns (and cache keys) for every position within the same column, and shifts by exactly one
/// `step` per column.
pub fn snap_pos(pos: f64, step: f64) -> f64 {
    if step > 0.0 { (pos / step).round() * step } else { pos }
}

pub type Tracks = [Option<Arc<dyn SampleSource>>; 2];

pub struct Request {
    pub generation: u64,
    /// Columns to render: the visible width plus the overscan on both sides.
    pub cols: usize,
    pub spec_rows: usize,
    pub env_rows: usize,
    /// Waveform rows. A pane that is hidden has 0 rows; the panes are stacked in `view.pane_order`.
    pub wave_rows: usize,
    pub view: View,
    pub tracks: Tracks,
}

pub struct Output {
    pub generation: u64,
    pub image: ColorImage,
    /// The view and the number of columns the picture was rendered for.
    pub view: View,
    pub cols: usize,
    /// False while some columns are still waiting for decoded audio.
    pub complete: bool,
}

pub struct Renderer {
    tx: Sender<Request>,
    rx: Receiver<Output>,
}

impl Renderer {
    pub fn new(ctx: &egui::Context, cache: Arc<ColumnCache>) -> Self {
        let (tx, req_rx) = crossbeam_channel::unbounded::<Request>();
        let (out_tx, rx) = crossbeam_channel::unbounded();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("renderer".into())
            .spawn(move || {
                while let Ok(mut req) = req_rx.recv() {
                    while let Ok(newer) = req_rx.try_recv() {
                        req = newer;
                    }
                    let out = render(&cache, &req);
                    if out_tx.send(out).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    // Warm the cache just outside the (overscanned) picture; abandoned as soon as a newer request waits.
                    preload(&cache, &req, &|| !req_rx.is_empty());
                }
            })
            .expect("spawn renderer");
        Self { tx, rx }
    }

    pub fn submit(&self, req: Request) {
        let _ = self.tx.send(req);
    }

    /// Latest finished image, if any arrived since the last call.
    pub fn poll(&self) -> Option<Output> {
        self.rx.try_iter().last()
    }
}

/// Which bins make up one row of the picture.
#[derive(Clone, Copy)]
enum RowBins {
    None,
    /// Interpolate between `lo` and `lo + 1`.
    Lerp(u32, f32),
    /// Several bins fall into this row: take the loudest.
    Max(u32, u32),
}

fn row_map(view: &View, rows: usize, n: usize, rate: u32) -> Vec<RowBins> {
    let bin_hz = rate as f64 / n as f64;
    let nbins = n / 2;
    (0..rows)
        .map(|y| {
            let f_mid = view.freq_at((y as f64 + 0.5) / rows as f64);
            if f_mid >= rate as f64 / 2.0 || f_mid < 0.0 {
                return RowBins::None;
            }
            let fa = view.freq_at(y as f64 / rows as f64);
            let fb = view.freq_at((y + 1) as f64 / rows as f64);
            let (b_lo, b_hi) = (fa.min(fb) / bin_hz, fa.max(fb) / bin_hz);
            if b_hi - b_lo > 1.0 {
                let lo = (b_lo.round() as usize).min(nbins - 1);
                let hi = (b_hi.round() as usize).clamp(lo + 1, nbins);
                RowBins::Max(lo as u32, hi as u32)
            } else {
                let b = f_mid / bin_hz;
                let lo = (b.floor() as usize).min(nbins - 2);
                RowBins::Lerp(lo as u32, (b - lo as f64) as f32)
            }
        })
        .collect()
}

fn sample(col: &Column, map: RowBins) -> f32 {
    if col.bins.is_empty() {
        return 0.0;
    }
    match map {
        RowBins::None => 0.0,
        RowBins::Lerp(lo, a) => {
            let lo = lo as usize;
            // Bins the column lacks count as silent.
            let at = |i: usize| col.bins.get(i).copied().unwrap_or(0.0);
            at(lo) + (at(lo + 1) - at(lo)) * a
        }
        RowBins::Max(lo, hi) => {
            let hi = (hi as usize).min(col.bins.len());
            col.bins.get(lo as usize..hi).map_or(0.0, |b| b.iter().copied().fold(0.0, f32::max))
        }
    }
}

enum Slot {
    Pending,
    Ready(Arc<Column>),
}

const RED_L: Color32 = Color32::from_rgb(255, 0, 0);
/// Colour of the hdaudio-tools scheme where both tracks match, both themes (also the level meter's overlap).
const HT_BOTH: Color32 = Color32::from_rgb(255, 255, 0);
/// Same for the hdaudio-tools improved scheme (a darker yellow).
const HT_IMPROVED_BOTH: Color32 = Color32::from_rgb(242, 204, 0);
const GREEN_L: Color32 = Color32::from_rgb(0, 255, 0);

/// Track 1 colour of the hdsync scheme (orange).
const PC_C1: Color32 = Color32::from_rgb(255, 140, 0);
/// Track 2 colour of the hdsync scheme (blue).
const PC_C2: Color32 = Color32::from_rgb(0, 115, 255);

impl ColorScheme {
    /// Colours of this scheme for labels and menu samples: [original, overlap, second track].
    /// `custom` is used by the Custom scheme.
    pub fn sample_colors(&self, light: bool, custom: [Color32; 3]) -> [Color32; 3] {
        use crate::icons::{TRACK1, TRACK2};
        match self {
            ColorScheme::HdaudioTools => [TRACK1, HT_BOTH, TRACK2],
            ColorScheme::HdaudioToolsImproved => [TRACK1, HT_IMPROVED_BOTH, TRACK2],
            ColorScheme::Hdsync => [PC_C1, if light { PC_BOTH_LIGHT } else { PC_BOTH_DARK }, PC_C2],
            ColorScheme::Custom => custom,
        }
    }
}

/// Dark theme spectrogram background (darker than the egui panels).
pub const DARK_BG: Color32 = Color32::from_rgb(20, 20, 24);
/// Dark theme background while columns are still being computed.
const DARK_PENDING: Color32 = Color32::from_rgb(20, 20, 46);
/// Dark theme envelope band background.
const DARK_ENV_BG: Color32 = DARK_BG;

/// Dark theme spectrogram pixel: (v1, v2, 0) over the dark background, which shows through where silent.
/// The part both tracks share, min(v1, v2), is drawn in `both` (pure yellow gives plain (v1, v2, 0)).
fn dark_pixel(v1: u8, v2: u8, pending: bool, both: Color32) -> Color32 {
    let bg = if pending { DARK_PENDING } else { DARK_BG };
    let k = 1.0 - v1.max(v2) as f32 / 255.0;
    let m = v1.min(v2) as f32;
    let ch = |only: f32, both: u8, b: u8| (only + m * both as f32 / 255.0 + b as f32 * k).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(
        ch(v1 as f32 - m, both.r(), bg.r()),
        ch(v2 as f32 - m, both.g(), bg.g()),
        ch(0.0, both.b(), bg.b()),
    )
}

/// Colour of the hdsync scheme where both tracks match, dark theme (also the level meter's overlap).
const PC_BOTH_DARK: Color32 = Color32::from_rgb(215, 215, 215);
/// Colour of the hdsync scheme where both tracks match, light theme (also the level meter's overlap).
const PC_BOTH_LIGHT: Color32 = Color32::from_rgb(45, 45, 45);

/// Palette scheme pixel (hdsync, custom): `pal` = [original, overlap, second], original -> overlap -> second
/// by v2/(v1+v2), blended from the background by max(v1, v2).
fn pc_pixel(v1: u8, v2: u8, bg: Color32, pal: [Color32; 3]) -> Color32 {
    let [c1, both, c2] = pal;
    if v1 == 0 && v2 == 0 {
        return bg;
    }
    let t = v2 as f32 / (v1 as f32 + v2 as f32);
    let (from, to, f) = if t < 0.5 { (c1, both, t * 2.0) } else { (both, c2, (t - 0.5) * 2.0) };
    let a = v1.max(v2) as f32 / 255.0;
    let ch = |p: u8, q: u8, b: u8| {
        let pal = p as f32 + (q as f32 - p as f32) * f;
        (b as f32 + (pal - b as f32) * a).round().clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(ch(from.r(), to.r(), bg.r()), ch(from.g(), to.g(), bg.g()), ch(from.b(), to.b(), bg.b()))
}

/// Light theme spectrogram pixel from the two track values (hdaudio-tools schemes; `both` is the overlap colour).
fn light_pixel(v1: u8, v2: u8, pending: bool, both: Color32) -> Color32 {
    let m = v1.max(v2);
    if m == 0 {
        return if pending { Color32::from_rgb(232, 236, 250) } else { Color32::WHITE };
    }
    let t = v2 as f32 / (v1 as f32 + v2 as f32);
    let (from, to, f) = if t < 0.5 { (RED_L, both, t * 2.0) } else { (both, GREEN_L, (t - 0.5) * 2.0) };
    let mix = |a: u8, b: u8| a as f32 + (b as f32 - a as f32) * f;
    let a = m as f32 / 255.0;
    let ch = |a_: u8, b_: u8| (255.0 - a * (255.0 - mix(a_, b_))).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(ch(from.r(), to.r()), ch(from.g(), to.g()), ch(from.b(), to.b()))
}

/// A colour at the 215/255 brightness of the dark level meter fills.
fn scale_215(c: Color32) -> Color32 {
    let s = |v: u8| (v as f32 * 215.0 / 255.0).round() as u8;
    Color32::from_rgb(s(c.r()), s(c.g()), s(c.b()))
}

/// The gain of the original's fill at timeline time `t`: the crossfade envelope times the original's gain and
/// compressor. Where the compressor's gain curve is not computed yet (or it is off) only the static gain counts.
fn fill_gain(view: &View, env: Option<&GainEnvelope>, t: f64) -> f32 {
    let fade = view.edit.fill_gain(t);
    if fade <= 0.0 {
        return 0.0;
    }
    fade * original_gain(view, env, t)
}

/// The gain of the original track itself at timeline time `t` (level meter and waveform; the spectrogram of
/// the original stays unchanged): the compressor's gain curve, or the static gain where the
/// curve is not computed yet or the compressor is off.
fn original_gain(view: &View, env: Option<&GainEnvelope>, t: f64) -> f32 {
    env.and_then(|e| e.gain_at(t)).unwrap_or_else(|| view.edit.original_fx.static_gain())
}

/// One cache entry a column needs.
struct PartReq<'a> {
    /// Gain of this part in the column.
    gain: f32,
    /// True for the original's part that fills a gap of the second track.
    from_original: bool,
    src: &'a dyn SampleSource,
    center: f64,
    n: usize,
    squeeze: f64,
}

/// The cache entries the column at timeline time `t` of `track` is made of (see `render`).
/// Shared by the visible render and the preload so both use identical cache keys.
fn column_parts<'a>(
    view: &View,
    track: usize,
    t: f64,
    src: &'a dyn SampleSource,
    original: Option<&'a dyn SampleSource>,
    env: Option<&GainEnvelope>,
) -> Vec<PartReq<'a>> {
    let rate = src.rate();
    let n = spectrum::fft_size(rate, view.window_ms);
    let squeeze = view.squeeze(track);
    let part = |gain: f32, offset: f64| PartReq {
        gain,
        from_original: false,
        src,
        center: view.source_time(track, t, offset) * rate as f64,
        n,
        squeeze,
    };
    if track == 0 {
        return vec![part(1.0, 0.0)];
    }
    let mut gains = Vec::new();
    view.edit.gains(t, &mut gains);
    let mut parts: Vec<PartReq> = gains.into_iter().map(|(v, g)| part(g, view.edit.voice_offset(v))).collect();
    let fill = fill_gain(view, env, t);
    if let (Some(orig), true) = (original, fill > 0.0) {
        let rate0 = orig.rate();
        parts.push(PartReq {
            gain: fill,
            from_original: true,
            src: orig,
            center: t * rate0 as f64,
            n: spectrum::fft_size(rate0, view.window_ms),
            squeeze: 1.0,
        });
    }
    parts
}

/// Fills the cache for `ceil(10%)` of the picture width (which already includes the overscan) left and right of the picture, with the
/// same keys those columns get once scrolled into view. Builds no pixels, never waits for
/// decoding, and stops as soon as `abort` says so.
fn preload(cache: &ColumnCache, req: &Request, abort: &(dyn Fn() -> bool + Sync)) {
    if req.spec_rows + req.env_rows == 0 {
        return;
    }
    let view = &req.view;
    let cols = req.cols.max(1);
    let extra = (cols as f64 * 0.10).ceil() as i64;
    let original = req.tracks[0].as_ref().map(|s| s.as_ref());
    // Nearest to the picture first, so an abandoned preload still covers the first scrolled pixels.
    let positions: Vec<i64> = (0..extra).flat_map(|i| [-1 - i, cols as i64 + i]).collect();
    for track in 0..2 {
        let Some(src) = req.tracks[track].as_ref().filter(|_| view.shown[track]) else { continue };
        for batch in positions.chunks(64) {
            if abort() {
                return;
            }
            batch.par_iter().for_each(|&c| {
                if abort() {
                    return;
                }
                let t = view.column_time_at(c, cols);
                for p in column_parts(view, track, t, src.as_ref(), original, None) {
                    let _ = cache.get(p.src, p.center, p.n, p.squeeze, false);
                }
            });
        }
    }
}

/// What one track shows in one waveform column.
#[derive(Clone, Copy)]
enum WaveCol {
    /// Nothing (no track, a silent gap, outside the file).
    None,
    /// Some of the audio is not decoded yet.
    Pending,
    /// Lowest and highest sample, -1..=1.
    Bar(f32, f32),
}

/// The waveform column at timeline time `t` of `track`, made of the same parts as the spectrogram column
/// (`column_parts`): track 1; the audible segments of track 2 (read at `view.source_time`, so offsets and
/// stretch apply) with their gains; the original's fill with fill gain x the original's gain and compressor. The parts add up: a
/// fade scales a part's samples, so does the gain of a part that overlaps another.
/// `own` is the track's source and its summary; `original` the same for the original.
fn wave_column(
    view: &View,
    track: usize,
    t: f64,
    own: (&dyn SampleSource, &crate::wave::Summary),
    original: Option<(&dyn SampleSource, &crate::wave::Summary)>,
    env: Option<&GainEnvelope>,
) -> WaveCol {
    use crate::wave::Span;
    let half = view.step / 2.0;
    let (mut lo_sum, mut hi_sum) = (0f32, 0f32);
    let (mut any, mut pending) = (false, false);
    let mut add = |gain: f32, src: &dyn SampleSource, sum: &crate::wave::Summary, a: f64, b: f64| {
        // Whole samples; a column narrower than a few samples also takes the one before, so the line stays connected.
        let (mut lo, mut hi) = (a.floor() as i64, b.floor() as i64);
        if hi <= lo {
            hi = lo + 1;
        }
        if hi - lo < 3 {
            lo -= 1;
        }
        match sum.range(src, lo, hi) {
            Span::Pending => pending = true,
            Span::Empty => {}
            Span::Range(mn, mx) => {
                lo_sum += gain * mn;
                hi_sum += gain * mx;
                any = true;
            }
        }
    };
    let (src, sum) = own;
    let rate = src.rate() as f64;
    if track == 0 {
        add(original_gain(view, env, t), src, sum, (t - half) * rate, (t + half) * rate);
    } else {
        let mut gains = Vec::new();
        view.edit.gains(t, &mut gains);
        for (v, g) in gains {
            let off = view.edit.voice_offset(v);
            add(g, src, sum, view.source_time(track, t - half, off) * rate, view.source_time(track, t + half, off) * rate);
        }
        let fill = fill_gain(view, env, t);
        if let (Some((orig, orig_sum)), true) = (original, fill > 0.0) {
            let rate0 = orig.rate() as f64;
            add(fill, orig, orig_sum, (t - half) * rate0, (t + half) * rate0);
        }
    }
    if pending {
        WaveCol::Pending
    } else if any {
        WaveCol::Bar(lo_sum.clamp(-1.0, 1.0), hi_sum.clamp(-1.0, 1.0))
    } else {
        WaveCol::None
    }
}

fn render(cache: &ColumnCache, req: &Request) -> Output {
    let view = &req.view;
    let cols = req.cols.max(1);
    let top_rows = req.spec_rows + req.env_rows;
    let rows = top_rows + req.wave_rows;

    // Per column and track: the parts that make up the column, each with its gain
    // (the original has one part; the second track one per audible segment, none in a silent gap, and one
    // more for the original where a gap is filled from it; `true` marks that part: its bins are the original's).
    type Parts = Vec<(f32, Slot, bool)>;
    let mut slots: [Vec<Parts>; 2] = [Vec::new(), Vec::new()];
    let mut maps: [Vec<RowBins>; 2] = [Vec::new(), Vec::new()];
    let original = req.tracks[0].clone();
    // The compressor's gain curve of the original, when an original is loaded and the compressor is on
    // (the original itself in the level meter and waveform, and its fills, use it).
    let env = original
        .as_ref()
        .and_then(|o| cache.envelopes.get(o, &view.edit.original_fx));
    let env_ref = env.as_deref();
    for (track, src) in req.tracks.iter().enumerate() {
        let Some(src) = src else {
            slots[track] = (0..cols).map(|_| Vec::new()).collect();
            continue;
        };
        src.cancel_queued();
        // Only the waveform is shown, or this track is hidden: no spectra are needed.
        if top_rows == 0 {
            slots[track] = (0..cols).map(|_| Vec::new()).collect();
            continue;
        }
        let rate = src.rate();
        let n = spectrum::fft_size(rate, view.window_ms);
        // The row map of a hidden original is still needed: the second track's fills read the original's bins with it.
        maps[track] = row_map(view, req.spec_rows, n, rate);
        if !view.shown[track] {
            slots[track] = (0..cols).map(|_| Vec::new()).collect();
            continue;
        }
        slots[track] = (0..cols)
            .into_par_iter()
            .map(|c| {
                let t = view.column_time(c, cols);
                column_parts(view, track, t, src.as_ref(), original.as_deref(), env_ref)
                    .into_iter()
                    .map(|p| {
                        let slot = match cache.get(p.src, p.center, p.n, p.squeeze, false) {
                            Some(col) => Slot::Ready(col),
                            None => Slot::Pending,
                        };
                        (p.gain, slot, p.from_original)
                    })
                    .collect()
            })
            .collect();
    }
    // Not complete until the compressor's gain curve is: the picture is drawn again when it is ready.
    let complete = slots.iter().flatten().flatten().all(|(_, s, _)| !matches!(s, Slot::Pending)) && env.as_ref().is_none_or(|e| e.is_complete());

    // Waveform: per column and track the lowest and highest sample.
    let mut wave: [Vec<WaveCol>; 2] = [Vec::new(), Vec::new()];
    if req.wave_rows > 0 {
        let sums: [Option<Arc<crate::wave::Summary>>; 2] = [0, 1].map(|i| {
            req.tracks[i].as_ref().map(|src| {
                let sum = cache.waves.summary(src.id());
                sum.extend(src.as_ref());
                sum
            })
        });
        let orig = req.tracks[0].as_deref().zip(sums[0].as_deref());
        for track in 0..2 {
            wave[track] = match (req.tracks[track].as_deref(), sums[track].as_deref()) {
                (Some(src), Some(sum)) if view.shown[track] => (0..cols)
                    .into_par_iter()
                    .map(|c| wave_column(view, track, view.column_time(c, cols), (src, sum), orig, env_ref))
                    .collect(),
                _ => vec![WaveCol::None; cols],
            };
        }
    }
    let complete = complete && !wave.iter().flatten().any(|w| matches!(w, WaveCol::Pending));

    let mut pixels = vec![Color32::BLACK; cols * rows];
    let brightness = view.brightness;
    let light = view.light;
    let env_rows = req.env_rows;
    // `mg`: gain of the column in the meter (the original's gain and compressor for track 0, else 1). The
    // spectrogram pixels never use it.
    let env_level = |parts: &Parts, mg: f32| -> f32 {
        if mg <= 0.0 {
            return 0.0;
        }
        let db_of = |col: &Column| match view.envelope {
            Envelope::Rms => Some(col.rms_db),
            Envelope::Peak => Some(col.peak_db),
            Envelope::Off => None,
        };
        let db = match parts.as_slice() {
            [(g, Slot::Ready(col), _)] if *g == 1.0 => match db_of(col) {
                Some(db) => db + 20.0 * mg.log10(),
                None => return 0.0,
            },
            // Several parts (or a fade): add the amplitudes, weighted by the gains.
            parts => {
                let mut amp = 0.0f32;
                for (g, slot, _) in parts {
                    if let Slot::Ready(col) = slot {
                        match db_of(col) {
                            Some(db) => amp += g * 10f32.powf(db / 20.0),
                            None => return 0.0,
                        }
                    }
                }
                if amp <= 0.0 {
                    return 0.0;
                }
                20.0 * (amp * mg).log10()
            }
        };
        let frac = if view.meter_linear { 10f32.powf(db / 20.0) } else { (db + ENV_RANGE_DB) / ENV_RANGE_DB };
        frac.clamp(0.0, 1.0) * env_rows as f32
    };
    let levels: [Vec<f32>; 2] = [
        slots[0]
            .iter()
            .enumerate()
            .map(|(c, s)| if view.shown[0] { env_level(s, original_gain(view, env_ref, view.column_time(c, cols))) } else { 0.0 })
            .collect(),
        slots[1].iter().map(|s| env_level(s, 1.0)).collect(),
    ];

    // Overlap colour of the hdaudio-tools schemes and palette of the hdsync / custom schemes.
    let ht_both = if view.scheme == ColorScheme::HdaudioToolsImproved { HT_IMPROVED_BOTH } else { HT_BOTH };
    let palette = match view.scheme {
        ColorScheme::Hdsync => Some(view.scheme.sample_colors(light, view.custom)),
        ColorScheme::Custom => Some(view.custom),
        _ => None,
    };
    let spec_bg = |pending: bool| match (light, pending) {
        (true, true) => Color32::from_rgb(232, 236, 250),
        (true, false) => Color32::WHITE,
        (false, true) => DARK_PENDING,
        (false, false) => DARK_BG,
    };
    // Level meter: [original, second, overlap] and background, the same for every pixel.
    let (meter, meter_bg) = {
        let dim = |c: Color32| if light { c } else { scale_215(c) };
        let bg = if light { Color32::from_rgb(246, 246, 249) } else { DARK_ENV_BG };
        let [c1, both, c2] = match view.scheme {
            ColorScheme::HdaudioTools | ColorScheme::HdaudioToolsImproved => {
                let both = if !light && view.scheme == ColorScheme::HdaudioTools { scale_215(HT_BOTH) } else { ht_both };
                [dim(RED_L), both, dim(GREEN_L)]
            }
            ColorScheme::Hdsync => [dim(PC_C1), if light { PC_BOTH_LIGHT } else { PC_BOTH_DARK }, dim(PC_C2)],
            ColorScheme::Custom => view.custom,
        };
        ([c1, c2, both], bg)
    };

    // First image row of each pane [spectrogram, level meter, waveform].
    let pane_rows = [req.spec_rows, req.env_rows, req.wave_rows];
    let mut starts = [0usize; 3];
    let mut acc = 0;
    for &p in &view.pane_order {
        starts[p] = acc;
        acc += pane_rows[p];
    }
    pixels.par_chunks_mut(cols).enumerate().for_each(|(y, line)| {
        let pane = (0..3).find(|&p| y >= starts[p] && y < starts[p] + pane_rows[p]).unwrap_or(0);
        if pane == 2 {
            // Waveform: a bar from the lowest to the highest sample around the centre line.
            let half = req.wave_rows as f32 / 2.0;
            let centre = (y - starts[2]) as f32 + 0.5;
            let lit = |w: WaveCol| match w {
                WaveCol::Bar(lo, hi) => {
                    let (mut top, mut bottom) = (half - hi * half, half - lo * half);
                    if bottom - top < 1.0 {
                        let mid = (top + bottom) / 2.0;
                        (top, bottom) = (mid - 0.5, mid + 0.5);
                    }
                    centre >= top && centre < bottom
                }
                _ => false,
            };
            for (c, px) in line.iter_mut().enumerate() {
                let (w0, w1) = (wave[0][c], wave[1][c]);
                let pending = matches!(w0, WaveCol::Pending) || matches!(w1, WaveCol::Pending);
                *px = match (lit(w0), lit(w1)) {
                    (false, false) => if pending { spec_bg(true) } else { meter_bg },
                    (true, false) => meter[0],
                    (false, true) => meter[1],
                    (true, true) => meter[2],
                };
            }
            return;
        }
        if pane == 0 {
            let y = y - starts[0];
            let m0 = maps[0].get(y).copied().unwrap_or(RowBins::None);
            let m1 = maps[1].get(y).copied().unwrap_or(RowBins::None);
            for (c, px) in line.iter_mut().enumerate() {
                let mut pending = false;
                let mut value = |parts: &Parts, map: RowBins| -> u8 {
                    let mut sum = 0.0f32;
                    for (g, slot, from_original) in parts {
                        match slot {
                            Slot::Ready(col) => sum += sample(col, if *from_original { m0 } else { map }) * g,
                            Slot::Pending => pending = true,
                        }
                    }
                    (sum * brightness).min(255.0) as u8
                };
                let r = value(&slots[0][c], m0);
                let g = value(&slots[1][c], m1);
                *px = match palette {
                    Some(pal) => pc_pixel(r, g, spec_bg(pending), pal),
                    None if light => light_pixel(r, g, pending, ht_both),
                    None => dark_pixel(r, g, pending, ht_both),
                };
            }
        } else {
            let ey = y - starts[1];
            // Distance of this row from the edge the bars grow from.
            let dist = if view.meter_down { (ey + 1) as f32 } else { (env_rows - ey) as f32 };
            for (c, px) in line.iter_mut().enumerate() {
                *px = match (levels[0][c] >= dist, levels[1][c] >= dist) {
                    (false, false) => meter_bg,
                    (true, false) => meter[0],
                    (false, true) => meter[1],
                    (true, true) => meter[2],
                };
            }
        }
    });

    Output {
        generation: req.generation,
        image: ColorImage::new([cols, rows.max(1)], if rows == 0 { vec![Color32::BLACK; cols] } else { pixels }),
        complete,
        view: req.view.clone(),
        cols: req.cols,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// The dark hdaudio-tools pixel formula before the overlap colour became a parameter.
    fn old_dark_pixel(v1: u8, v2: u8, pending: bool) -> Color32 {
        let bg = if pending { DARK_PENDING } else { DARK_BG };
        let k = 1.0 - v1.max(v2) as f32 / 255.0;
        let ch = |c: u8, b: u8| (c as f32 + b as f32 * k).round().clamp(0.0, 255.0) as u8;
        Color32::from_rgb(ch(v1, bg.r()), ch(v2, bg.g()), ch(0, bg.b()))
    }

    #[test]
    fn hdaudio_tools_pixels_unchanged() {
        for pending in [false, true] {
            for v1 in 0..=255u8 {
                for v2 in 0..=255u8 {
                    assert_eq!(dark_pixel(v1, v2, pending, HT_BOTH), old_dark_pixel(v1, v2, pending), "{v1} {v2} {pending}");
                }
            }
        }
    }

    #[test]
    fn overlap_colours() {
        assert_eq!(dark_pixel(255, 255, false, HT_BOTH), Color32::from_rgb(255, 255, 0));
        assert_eq!(light_pixel(255, 255, false, HT_BOTH), Color32::from_rgb(255, 255, 0));
        assert_eq!(dark_pixel(255, 255, false, HT_IMPROVED_BOTH), HT_IMPROVED_BOTH);
        assert_eq!(light_pixel(255, 255, false, HT_IMPROVED_BOTH), HT_IMPROVED_BOTH);
        assert_eq!(dark_pixel(255, 0, false, HT_IMPROVED_BOTH), Color32::from_rgb(255, 0, 0));
        assert_eq!(dark_pixel(0, 255, false, HT_IMPROVED_BOTH), Color32::from_rgb(0, 255, 0));
    }

    struct Mem(u64, Vec<f32>);

    impl SampleSource for Mem {
        fn id(&self) -> u64 {
            self.0
        }
        fn rate(&self) -> u32 {
            16000
        }
        fn len(&self) -> Option<i64> {
            Some(self.1.len() as i64)
        }
        fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                let n = start + i as i64;
                *o = if n >= 0 { self.1.get(n as usize).copied().unwrap_or(0.0) } else { 0.0 };
            }
            true
        }
        fn version(&self) -> u64 {
            0
        }
    }

    fn noise(seconds: usize, seed: u64) -> Vec<f32> {
        let mut state = seed;
        (0..seconds * 16000)
            .map(|i| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let r = ((state >> 33) as f64) / (1u64 << 31) as f64 - 0.5;
                (r * (0.2 + 0.8 * ((i / 4000) % 3) as f64 / 2.0)) as f32
            })
            .collect()
    }

    fn mem_tracks() -> Tracks {
        let a: Arc<dyn SampleSource> = Arc::new(Mem(101, noise(20, 1)));
        let b: Arc<dyn SampleSource> = Arc::new(Mem(102, noise(20, 2)));
        [Some(a), Some(b)]
    }

    #[test]
    fn squeeze_follows_the_heard_pitch() {
        let mut v = mem_view(0.0);
        v.ratio = 0.96;
        let p = 2f64.powf(100.0 / 1200.0);
        for (mode, cents, want) in [
            (StretchMode::Resample, 0.0, 0.96),
            (StretchMode::Resample, 100.0, 0.96 * p),
            (StretchMode::Untouched, 0.0, 1.0),
            (StretchMode::Untouched, 100.0, p),
            // Time-stretch keeps the setting but does not apply it.
            (StretchMode::TimeStretch, 100.0, 1.0),
        ] {
            v.mode = mode;
            v.edit.pitch_cents = cents;
            assert_eq!(v.squeeze(1), want, "{mode:?} {cents}");
            assert_eq!(v.squeeze(0), 1.0);
        }
    }

    fn mem_view(pos: f64) -> View {
        View {
            pos,
            edit: Edit::new(0.0),
            step: 0.010,
            mode: StretchMode::Untouched,
            ratio: 1.0,
            fmax: 8000.0,
            log_freq: false,
            window_ms: 43.0,
            brightness: 32.0,
            envelope: Envelope::Rms,
            scheme: ColorScheme::HdaudioTools,
            custom: [Color32::BLACK; 3],
            light: false,
            low_at_top: true,
            meter_down: false,
            meter_linear: false,
            pane_order: [0, 1, 2],
            u_lo: 0.0,
            u_hi: 1.0,
            shown: [true, true],
        }
    }

    fn mem_req(pos: f64, cols: usize, tracks: &Tracks) -> Request {
        Request { generation: 1, cols, spec_rows: 40, env_rows: 20, wave_rows: 20, view: mem_view(pos), tracks: tracks.clone() }
    }

    fn column(out: &Output, c: usize) -> Vec<Color32> {
        let w = out.image.resolution()[0];
        (0..out.image.resolution()[1]).map(|y| out.image.pixels()[y * w + c]).collect()
    }

    #[test]
    fn columns_in_a_repeat_gap_read_the_copy() {
        use crate::cut::{GapFill, GapMode};
        let tracks = mem_tracks();
        let mut view = mem_view(1.0);
        let fill = GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.1, ..GapFill::default() };
        // Gap from 1.0 s to 1.5 s; the copy is read with offset -0.6 s.
        view.edit = Edit { cuts: vec![1.0], resume: vec![1.0], head: None, tail: None, offsets: vec![0.0, -0.5], gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 };
        let src = tracks[1].as_ref().unwrap();
        let parts = column_parts(&view, 1, 1.25, src.as_ref(), None, None);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].gain, 1.0);
        assert!((parts[0].center - 0.65 * 16000.0).abs() < 1e-6, "{}", parts[0].center);
        // In the crossfade out of the copy both the copy and the right segment are read.
        assert_eq!(column_parts(&view, 1, 1.55, src.as_ref(), None, None).len(), 2);
    }

    fn hidden_req(pos: f64, cols: usize, tracks: &Tracks, shown: [bool; 2]) -> Request {
        let mut req = mem_req(pos, cols, tracks);
        req.view.shown = shown;
        req
    }

    #[test]
    fn hidden_track_renders_like_a_missing_one() {
        let tracks = mem_tracks();
        let cache = ColumnCache::default();
        for (hidden, only) in [(0usize, 1usize), (1, 0)] {
            let mut shown = [true, true];
            shown[hidden] = false;
            let mut lone: Tracks = [None, None];
            lone[only] = tracks[only].clone();
            let a = render(&cache, &hidden_req(8.0, 100, &tracks, shown));
            let b = render(&ColumnCache::default(), &mem_req(8.0, 100, &lone));
            assert_eq!(a.image.pixels(), b.image.pixels(), "hidden {hidden}");
            assert!(a.complete);
            // Showing it again changes the picture.
            let c = render(&cache, &mem_req(8.0, 100, &tracks));
            assert_ne!(a.image.pixels(), c.image.pixels());
        }
    }

    #[test]
    fn hidden_original_keeps_the_fill_of_a_gap() {
        use crate::cut::{GapFill, GapMode};
        let tracks = mem_tracks();
        let fill = GapFill { mode: GapMode::Original, crossfade: 0.2, ..GapFill::default() };
        let edit = Edit { cuts: vec![8.0], resume: vec![8.0], head: None, tail: None, offsets: vec![0.0, -1.0], gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 };
        let render_with = |tracks: &Tracks, shown: [bool; 2]| {
            let mut req = hidden_req(8.5, 100, tracks, shown);
            req.view.edit = edit.clone();
            render(&ColumnCache::default(), &req)
        };
        // The centre column is inside the gap: only the original's fill is audible there.
        let only_second = render_with(&[None, tracks[1].clone()], [true, true]);
        let hidden = render_with(&tracks, [false, true]);
        let shown = render_with(&tracks, [true, true]);
        let spec = |o: &Output| column(o, 50)[..40].to_vec();
        assert_ne!(spec(&hidden), spec(&only_second), "the fill is still drawn");
        // The original's own part is not drawn: with it the picture differs.
        assert_ne!(spec(&hidden), spec(&shown));
        // Away from the gap there is no fill: the hidden original draws nothing, like the second track alone.
        let away = |tracks: &Tracks, shown: [bool; 2]| {
            let mut req = hidden_req(4.0, 100, tracks, shown);
            req.view.edit = edit.clone();
            render(&ColumnCache::default(), &req).image.pixels().to_vec()
        };
        assert_eq!(away(&tracks, [false, true]), away(&[None, tracks[1].clone()], [true, true]));
        assert_ne!(away(&tracks, [false, true]), away(&tracks, [true, true]));
    }

    #[test]
    fn pad_is_ten_percent_within_the_limit() {
        assert_eq!(overscan_pad(1600, 16384), 160);
        assert_eq!(overscan_pad(101, 16384), 11);
        assert_eq!(overscan_pad(100, 16384), 10);
        assert_eq!(overscan_pad(1, 16384), 1);
        assert_eq!(overscan_pad(0, 16384), 0);
        // Limit reached: the wide width never exceeds it, also for odd leftovers.
        assert_eq!(overscan_pad(1600, 1700), 50);
        assert_eq!(overscan_pad(1600, 1701), 50);
        assert_eq!(overscan_pad(1600, 1602), 1);
        // Visible width at or above the limit: no overscan.
        assert_eq!(overscan_pad(2048, 2048), 0);
        assert_eq!(overscan_pad(3000, 2048), 0);
        for cols in [1usize, 2, 99, 100, 101, 1599, 1600, 2047] {
            let pad = overscan_pad(cols, 2048);
            assert!(cols + 2 * pad <= 2048.max(cols), "{cols}");
        }
    }

    #[test]
    fn snapping_follows_the_column_grid() {
        let step = 0.010;
        let a = snap_pos(12.3401, step);
        assert_eq!(a, snap_pos(12.3399, step));
        assert_eq!(a, snap_pos(12.3449, step));
        assert!((a - 12.34).abs() < 1e-9);
        assert!((snap_pos(12.3451, step) - a - step).abs() < 1e-9);
        for k in 0..50 {
            let d = snap_pos(5.0 + (k + 1) as f64 * step, step) - snap_pos(5.0 + k as f64 * step, step);
            assert!((d - step).abs() < 1e-9, "{k}: {d}");
        }
        assert!((snap_pos(7.3, step) - 7.3).abs() <= step / 2.0);
    }

    #[test]
    fn overscan_shows_the_right_audio() {
        let tracks = mem_tracks();
        let cache = ColumnCache::default();
        for visible in [100usize, 101] {
            let pad = overscan_pad(visible, 16384);
            let wide = visible + 2 * pad;
            let pos = 8.0;
            let narrow = render(&cache, &mem_req(pos, visible, &tracks));
            let w = render(&cache, &mem_req(pos, wide, &tracks));
            assert_eq!(w.image.resolution()[0], wide);
            for k in 0..visible {
                assert_eq!(column(&w, pad + k), column(&narrow, k), "visible {visible} k {k}");
            }
            // Scrolled by whole columns: the same columns, shifted.
            for n in [1usize, 3, 7] {
                let s = render(&cache, &mem_req(pos + n as f64 * 0.010, wide, &tracks));
                for c in 0..wide - n {
                    assert_eq!(column(&s, c), column(&w, c + n), "visible {visible} n {n} c {c}");
                }
            }
        }
    }

    #[test]
    fn scrolling_reuses_cached_columns() {
        let tracks = mem_tracks();
        let cache = ColumnCache::default();
        let req = mem_req(8.0, 120, &tracks);
        render(&cache, &req);
        preload(&cache, &req, &|| false);
        let before = cache.len();
        for n in [1.0, 5.0, -4.0, 12.0] {
            render(&cache, &mem_req(8.0 + n * 0.010, 120, &tracks));
        }
        assert_eq!(cache.len(), before);
    }

    #[test]
    #[ignore]
    fn render_speed() {
        let Some(tracks) = crate::testutil::load_tracks() else { return };
        let cache = ColumnCache::default();
        let view = View {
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
            custom: [Color32::BLACK; 3],
            light: false,
            low_at_top: true,
            meter_down: false,
            meter_linear: false,
            pane_order: [0, 1, 2],
            u_lo: 0.0,
            u_hi: 1.0,
            shown: [true, true],
        };
        let req = Request { generation: 1, cols: 1600, spec_rows: 700, env_rows: 90, wave_rows: 0, view, tracks };
        let cold_start = Instant::now();
        let mut out = render(&cache, &req);
        let cold = cold_start.elapsed();
        assert_eq!(out.image.resolution(), [1600, 790]);
        println!("cold render: {cold:.2?} (complete={})", out.complete);
        let wait = Instant::now();
        while !out.complete {
            assert!(wait.elapsed() < Duration::from_secs(60), "never completed");
            std::thread::sleep(Duration::from_millis(50));
            out = render(&cache, &req);
        }
        let warm_start = Instant::now();
        let out = render(&cache, &req);
        let warm = warm_start.elapsed();
        assert_eq!(out.image.resolution(), [1600, 790]);
        assert!(out.complete);
        println!("warm render: {warm:.2?}");
    }
    #[test]
    #[ignore]
    fn scroll_stability() {
        let Some(tracks) = crate::testutil::load_tracks() else { return };
        let cache = ColumnCache::default();
        let base = 60.0;
        let (cols, spec_rows) = (800usize, 400usize);
        println!("{:>10} {:>14} {:>14} {:>14}", "shift", "g/r 6-8k", "g/r 2-6k", "yellow 2-6k");
        let mut hi_ratios = Vec::new();
        let mut yellow = Vec::new();
        for k in 0..8 {
            let view = View {
                // Eighths of a 16 kHz sample: the fraction track 1 used to interpolate at.
                pos: base + k as f64 / 8.0 / 16000.0,
                edit: Edit::new(0.0),
                step: 0.010 * 4.0,
                mode: StretchMode::Resample,
                ratio: (24000.0 / 1001.0) / 25.0,
                fmax: 8000.0,
                log_freq: false,
                window_ms: 43.0,
                brightness: 32.0,
                envelope: Envelope::Rms,
                scheme: ColorScheme::HdaudioTools,
                custom: [Color32::BLACK; 3],
                light: false,
                low_at_top: true,
                meter_down: false,
                meter_linear: false,
                pane_order: [0, 1, 2],
                u_lo: 0.0,
                u_hi: 1.0,
                shown: [true, true],
            };
            let req = Request { generation: 1, cols, spec_rows, env_rows: 0, wave_rows: 0, view, tracks: tracks.clone() };
            let out = render(&cache, &req);
            assert!(out.complete);
            let stats = |y0: usize, y1: usize| {
                let (mut sr, mut sg, mut lit, mut yel) = (0f64, 0f64, 0usize, 0usize);
                for y in y0..y1 {
                    for x in 0..cols {
                        let p = out.image.pixels()[y * cols + x];
                        let (r, g) = (p.r() as f64, p.g() as f64);
                        if r.max(g) >= 40.0 {
                            lit += 1;
                            sr += r;
                            sg += g;
                            if r.min(g) / r.max(g) >= 0.6 {
                                yel += 1;
                            }
                        }
                    }
                }
                (sg / sr.max(1.0), yel as f64 / lit.max(1) as f64)
            };
            // Low frequencies are at the top: 6-8 kHz are the bottom quarter, 2-6 kHz the rows above.
            let (hi, _) = stats(spec_rows * 3 / 4, spec_rows);
            let (mid, yf) = stats(spec_rows / 4, spec_rows * 3 / 4);
            println!("{:>7}/8 s {hi:>14.4} {mid:>14.4} {yf:>14.4}", k);
            hi_ratios.push(hi);
            yellow.push(yf);
        }
        let max = hi_ratios.iter().cloned().fold(f64::MIN, f64::max);
        let min = hi_ratios.iter().cloned().fold(f64::MAX, f64::min);
        println!("6-8k g/r max/min = {:.4}", max / min);
        assert!(max / min < 1.05, "6-8 kHz colour balance varies: {}", max / min);
        let ymax = yellow.iter().cloned().fold(f64::MIN, f64::max);
        let ymin = yellow.iter().cloned().fold(f64::MAX, f64::min);
        assert!(ymin >= 0.99, "yellow fraction varies: {ymin}..{ymax}");
    }
}
