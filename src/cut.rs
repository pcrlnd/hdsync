//! The cut model of the second track and the cutting engine of the export.
//!
//! Timeline time `t` is the time on the original (the output time of the
//! export). `u` is the time on the second track after stretching; the track
//! is read at `u` (Untouched) or `u * ratio` (Resample, Time-stretch), with
//! `u = t + offset`.
//!
//! Cuts (positions in `u`, strictly increasing) split the second track into
//! segments. Every segment has its own offset, so it can be moved on the
//! timeline without moving the others (no ripple). At a join between two
//! segments the end of the left one (`e`) and the start of the right one (`s`)
//! on the timeline decide what happens:
//!
//! - `s == e`: the same continuous audio, no fade.
//! - `s > e` (gap): filled by the cut's [`GapFill`]: silence (the left segment fades out before
//!   `e`, the right one fades in after `s`), a repeat (the right segment is extended to the left
//!   so it replays the audio before the gap, crossfaded with the left one at `e`) or the original
//!   track (crossfaded in before `e` and out after `s`).
//! - `s < e` (overlap): equal-power crossfade over the whole overlap, which is
//!   widened to 5 ms around its middle when it is shorter.
//!
//! The output at `t` is the sum over segments of gain(t) times the second track
//! read with the segment's offset, plus fill_gain(t) times the original track.

pub use crate::drc::OriginalFx;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Length of the fades at gaps and the shortest crossfade at overlaps, in seconds.
pub const FADE: f64 = 0.005;

/// Offsets closer than this (seconds) are the same offset.
pub(crate) const SAME: f64 = 1e-9;

/// What fills a gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GapMode {
    /// The right segment is extended to the left: it replays the audio before the gap.
    Repeat,
    /// Silence, with fades at both sides.
    Silence,
    /// The original track, crossfaded in and out.
    Original,
}

impl GapMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Repeat => "repeat",
            Self::Silence => "silence",
            Self::Original => "original",
        }
    }
}

/// How a gap is filled (all times in seconds). Every cut has one; it is used whenever its join is a gap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GapFill {
    pub mode: GapMode,
    /// Silence: the left segment fades out and the right one fades in over this long (0..=0.5).
    pub fade: f64,
    /// Original: crossfade length at both ends of the fill (0..=2).
    pub crossfade: f64,
}

impl Default for GapFill {
    fn default() -> Self {
        Self { mode: GapMode::Silence, fade: FADE, crossfade: 0.2 }
    }
}

/// The cuts of the second track and the offset of every segment.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    /// Cut positions in `u`, strictly increasing.
    pub cuts: Vec<f64>,
    /// Offset of each segment (`cuts.len() + 1` entries): segment `k` is read at `t + offsets[k]`.
    pub offsets: Vec<f64>,
    /// How each cut is filled when its join is a gap (`cuts.len()` entries).
    pub gaps: Vec<GapFill>,
    /// Gain and compressor of every original fill.
    pub original_fx: OriginalFx,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinKind {
    Seamless,
    Gap,
    Overlap,
}

/// How two neighbouring segments are joined, on the timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Join {
    /// Index of the cut (the join of segments `index` and `index + 1`).
    pub index: usize,
    /// Where the left segment ends.
    pub e: f64,
    /// Where the right segment starts.
    pub s: f64,
    pub kind: JoinKind,
    /// The left segment fades out over this range (for an overlap: the crossfade range, also `b_fade`).
    pub a_fade: (f64, f64),
    /// The right segment fades in over this range.
    pub b_fade: (f64, f64),
    /// How the gap is filled (`Silence` for joins that are not gaps).
    pub mode: GapMode,
    /// Original fill: the crossfade from the left segment to the fill (the fill rises over it).
    pub fill_in: (f64, f64),
    /// Original fill: the crossfade from the fill to the right segment (the fill falls over it).
    pub fill_out: (f64, f64),
    /// Whether the join has an original fill.
    pub has_fill: bool,
}

/// What is at a timeline position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Inside segment `k`, outside any fade region.
    Inside(usize),
    /// In the silence between segments `before` and `after`.
    Gap { before: usize, after: usize },
    /// In the crossfade of segments `before` and `after`.
    Overlap { before: usize, after: usize },
}

/// Gain ramp over `(lo, hi)`: rising 0 -> 1 (sine) or falling 1 -> 0 (cosine). Exactly 0 / 1 outside.
fn ramp(t: f64, (lo, hi): (f64, f64), rising: bool) -> f64 {
    if hi <= lo {
        // A hard cut at `lo`.
        return if (t >= lo) == rising { 1.0 } else { 0.0 };
    }
    if t <= lo {
        return if rising { 0.0 } else { 1.0 };
    }
    if t >= hi {
        return if rising { 1.0 } else { 0.0 };
    }
    let x = (t - lo) / (hi - lo) * std::f64::consts::FRAC_PI_2;
    if rising { x.sin() } else { x.cos() }
}

impl Join {
    /// Gain of the left segment's side of this join.
    pub fn out_gain(&self, t: f64) -> f64 {
        match self.kind {
            JoinKind::Seamless => if t < self.e { 1.0 } else { 0.0 },
            _ => ramp(t, self.a_fade, false),
        }
    }

    /// Gain of the right segment's side of this join.
    pub fn in_gain(&self, t: f64) -> f64 {
        match self.kind {
            JoinKind::Seamless => if t >= self.e { 1.0 } else { 0.0 },
            _ => ramp(t, self.b_fade, true),
        }
    }

    /// Gain of the original track's fill at `t`: the crossfade envelope (0 unless this is a gap filled from the
    /// original). The original's own gain and compressor come on top of it.
    pub fn fill_gain(&self, t: f64) -> f64 {
        if !self.has_fill {
            return 0.0;
        }
        ramp(t, self.fill_in, true) * ramp(t, self.fill_out, false)
    }

    /// The timeline range in which the fill can be heard, if this join has one.
    pub fn fill_range(&self) -> Option<(f64, f64)> {
        self.has_fill.then_some((self.fill_in.0, self.fill_out.1))
    }

    /// Where the left segment can still be heard until.
    fn left_end(&self) -> f64 {
        self.a_fade.1
    }

    /// Where the right segment can be heard from.
    fn right_start(&self) -> f64 {
        match self.kind {
            JoinKind::Seamless => self.e,
            _ => self.b_fade.0,
        }
    }

    /// Middle of the join, for searching.
    pub fn mid(&self) -> f64 {
        (self.e + self.s) / 2.0
    }
}

impl Edit {
    /// One segment with `offset`, no cuts.
    pub fn new(offset: f64) -> Self {
        Self { cuts: Vec::new(), offsets: vec![offset], gaps: Vec::new(), original_fx: OriginalFx::default() }
    }

    /// Number of segments.
    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    /// Timeline range of segment `k`: `[u_lo - offset, u_hi - offset)`, infinite at the ends.
    pub fn span(&self, k: usize) -> (f64, f64) {
        let lo = if k == 0 { f64::NEG_INFINITY } else { self.cuts[k - 1] - self.offsets[k] };
        let hi = if k < self.cuts.len() { self.cuts[k] - self.offsets[k] } else { f64::INFINITY };
        (lo, hi)
    }

    /// Length of segment `k` that counts for clamping its fades (the first one starts at 0).
    fn fade_length(&self, k: usize) -> f64 {
        let (lo, hi) = self.span(k);
        let lo = if k == 0 { lo.max(0.0) } else { lo };
        (hi - lo).max(0.0)
    }

    /// The join of segments `j` and `j + 1`.
    pub fn join(&self, j: usize) -> Join {
        let c = self.cuts[j];
        let e = c - self.offsets[j];
        let s = c - self.offsets[j + 1];
        let plain = |kind, a_fade, b_fade| Join {
            index: j,
            e,
            s,
            kind,
            a_fade,
            b_fade,
            mode: GapMode::Silence,
            fill_in: (e, e),
            fill_out: (s, s),
            has_fill: false,
        };
        if (s - e).abs() <= SAME {
            return Join { s: e, fill_out: (e, e), ..plain(JoinKind::Seamless, (e, e), (e, e)) };
        }
        let (len_a, len_b) = (self.fade_length(j), self.fade_length(j + 1));
        if s > e {
            let fill = self.gaps.get(j).copied().unwrap_or_default();
            let (a, b) = match fill.mode {
                GapMode::Silence => (fill.fade.clamp(0.0, 0.5), fill.fade.clamp(0.0, 0.5)),
                GapMode::Original => (fill.crossfade.clamp(0.0, 2.0), fill.crossfade.clamp(0.0, 2.0)),
                GapMode::Repeat => (0.0, 0.0),
            };
            if fill.mode == GapMode::Repeat {
                // B plays from before `e` on; the crossfade is centred on `e`.
                let w = FADE.min(len_a / 2.0);
                let range = (e - w / 2.0, e + w / 2.0);
                return Join { mode: GapMode::Repeat, ..plain(JoinKind::Gap, range, range) };
            }
            let a = a.min(len_a / 2.0);
            let b = b.min(len_b / 2.0);
            let mut join = Join { mode: fill.mode, ..plain(JoinKind::Gap, (e - a, e), (s, s + b)) };
            if fill.mode == GapMode::Original {
                join.fill_in = join.a_fade;
                join.fill_out = join.b_fade;
                join.has_fill = true;
            }
            join
        } else {
            let d = e - s;
            let (lo, hi) = if d >= FADE {
                (s, e)
            } else {
                let w = d.max(FADE.min(len_a.min(len_b) / 2.0));
                let mid = (s + e) / 2.0;
                (mid - w / 2.0, mid + w / 2.0)
            };
            plain(JoinKind::Overlap, (lo, hi), (lo, hi))
        }
    }

    /// Every join, for drawing and the export.
    pub fn joins(&self) -> Vec<Join> {
        (0..self.cuts.len()).map(|j| self.join(j)).collect()
    }

    /// Gain of segment `k` at timeline time `t`, from precomputed joins.
    fn gain_in(joins: &[Join], k: usize, t: f64) -> f64 {
        let mut g = 1.0;
        if let Some(j) = k.checked_sub(1).and_then(|j| joins.get(j)) {
            g *= j.in_gain(t);
        }
        if let Some(j) = joins.get(k) {
            g *= j.out_gain(t);
        }
        g
    }

    /// Gain of segment `k` at timeline time `t`: the product of its left and right join gains.
    pub fn gain(&self, k: usize, t: f64) -> f64 {
        let mut g = 1.0;
        if k > 0 {
            g *= self.join(k - 1).in_gain(t);
        }
        if k < self.cuts.len() {
            g *= self.join(k).out_gain(t);
        }
        g
    }

    /// The timeline range in which segment `k` can have a gain above 0.
    fn active_range(&self, k: usize) -> (f64, f64) {
        let lo = if k == 0 { f64::NEG_INFINITY } else { self.join(k - 1).right_start() };
        let hi = if k < self.cuts.len() { self.join(k).left_end() } else { f64::INFINITY };
        (lo, hi)
    }

    /// The segments that can be heard somewhere in the timeline range `[t0, t1]`.
    pub fn segments_in(&self, t0: f64, t1: f64) -> Vec<usize> {
        (0..self.len())
            .filter(|&k| {
                let (lo, hi) = self.active_range(k);
                lo <= t1 && hi >= t0
            })
            .collect()
    }

    /// The first segment whose joins lie right of `t` (binary search on the middle of the joins).
    fn near(&self, t: f64) -> usize {
        let (mut lo, mut hi) = (0, self.cuts.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            let j = self.join(mid);
            if j.mid() <= t {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// What is at timeline time `t`.
    pub fn locate(&self, t: f64) -> Place {
        let k0 = self.near(t);
        for j in k0.saturating_sub(2)..(k0 + 2).min(self.cuts.len()) {
            let join = self.join(j);
            match join.kind {
                JoinKind::Gap if t >= join.e && t < join.s => return Place::Gap { before: j, after: j + 1 },
                JoinKind::Overlap if t >= join.a_fade.0 && t < join.a_fade.1 => return Place::Overlap { before: j, after: j + 1 },
                _ => {}
            }
        }
        Place::Inside(k0)
    }

    /// The segment a position line at `t` belongs to: in a gap or overlap the one after it.
    pub fn active_at(&self, t: f64) -> usize {
        match self.locate(t) {
            Place::Inside(k) => k,
            Place::Gap { after, .. } | Place::Overlap { after, .. } => after,
        }
    }

    /// All segments with a gain above 0 at `t`, with their gains. Looks only at the segments
    /// around `t` (found by binary search), so it is cheap; overlaps that span more than
    /// three segments are not fully mixed.
    pub fn gains(&self, t: f64, out: &mut Vec<(usize, f32)>) {
        out.clear();
        let k0 = self.near(t);
        for k in k0.saturating_sub(3)..(k0 + 4).min(self.len()) {
            let g = self.gain(k, t);
            if g > 0.0 {
                out.push((k, g as f32));
            }
        }
    }

    /// Total linear gain of the original track's fills at `t` (the sum over the gaps filled from the
    /// original). Looks only at the joins around `t`, so it is cheap.
    pub fn fill_gain(&self, t: f64) -> f32 {
        let k0 = self.near(t);
        let sum: f64 = (k0.saturating_sub(3)..(k0 + 3).min(self.cuts.len()))
            .filter(|&j| self.gaps.get(j).is_some_and(|g| g.mode == GapMode::Original))
            .map(|j| self.join(j).fill_gain(t))
            .sum();
        sum as f32
    }

    /// The timeline ranges in which an original fill can be heard.
    pub fn fill_ranges(&self) -> Vec<(f64, f64)> {
        self.joins().iter().filter_map(Join::fill_range).collect()
    }

    /// Whether an original fill can be heard somewhere in `[t0, t1]`.
    pub fn fill_audible(&self, t0: f64, t1: f64) -> bool {
        self.fill_ranges().iter().any(|r| r.0 <= t1 && r.1 >= t0)
    }

    /// Cuts the segment at timeline time `t`; both halves keep its offset and the new cut gets `fill`
    /// for when it becomes a gap. Returns the index of the new cut.
    /// `min_dist` (seconds of `u`) is the smallest distance to another cut.
    pub fn split(&mut self, t: f64, min_dist: f64, fill: GapFill) -> Result<usize, &'static str> {
        let Place::Inside(k) = self.locate(t) else {
            return Err("Click inside a segment, not in a gap or overlap.");
        };
        let u = t + self.offsets[k];
        let close = |c: Option<&f64>| c.is_some_and(|c| (c - u).abs() < min_dist);
        if close(k.checked_sub(1).and_then(|i| self.cuts.get(i))) || close(self.cuts.get(k)) {
            return Err("Too close to another cut.");
        }
        self.cuts.insert(k, u);
        self.offsets.insert(k + 1, self.offsets[k]);
        self.gaps.insert(k, fill);
        Ok(k)
    }

    /// Removes cut `j`: the merged segment keeps the left segment's offset.
    pub fn remove_cut(&mut self, j: usize) {
        self.cuts.remove(j);
        self.offsets.remove(j + 1);
        self.gaps.remove(j);
    }
}

/// The decoded (stretched) second track, read forward from a pipe and kept from the oldest frame still needed.
struct Window<R: Read> {
    reader: R,
    channels: usize,
    /// Frame index of `data[base * channels]`.
    start: i64,
    /// Frames before this offset into `data` are no longer needed.
    base: usize,
    data: Vec<f32>,
    pending: Vec<u8>,
    eof: bool,
}

impl<R: Read> Window<R> {
    fn new(reader: R, channels: usize) -> Self {
        Self { reader, channels, start: 0, base: 0, data: Vec::new(), pending: Vec::new(), eof: false }
    }

    fn end(&self) -> i64 {
        self.start + (self.data.len() / self.channels - self.base) as i64
    }

    /// Reads until frame `upto` (exclusive) is available or the input ends.
    fn fill(&mut self, upto: i64) -> io::Result<()> {
        let mut buf = vec![0u8; 1 << 16];
        while !self.eof && self.end() < upto {
            let n = match self.reader.read(&mut buf) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            self.pending.extend_from_slice(&buf[..n]);
            let whole = self.pending.len() / (4 * self.channels) * (4 * self.channels);
            self.data.extend(self.pending[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
            self.pending.drain(..whole);
        }
        Ok(())
    }

    /// Forgets the frames before `frame`.
    fn discard_before(&mut self, frame: i64) {
        let drop = (frame - self.start).clamp(0, (self.data.len() / self.channels - self.base) as i64) as usize;
        self.base += drop;
        self.start += drop as i64;
        if self.base > (1 << 20) && self.base * 2 > self.data.len() / self.channels {
            self.data.drain(..self.base * self.channels);
            self.base = 0;
        }
    }

    /// Adds `gain` times source frame `i` to `out`; nothing outside the decoded range (silence).
    fn add(&self, i: i64, gain: f32, out: &mut [f32]) {
        if i < self.start || i >= self.end() {
            return;
        }
        let at = (self.base + (i - self.start) as usize) * self.channels;
        for (o, s) in out.iter_mut().zip(&self.data[at..at + self.channels]) {
            *o += gain * s;
        }
    }

    /// Total number of source frames, once the input has ended.
    fn len(&self) -> Option<i64> {
        self.eof.then(|| self.end())
    }
}

/// Shared progress of a running cut, in output frames.
#[derive(Default)]
pub struct Progress {
    pub frames: AtomicU64,
    pub cancel: AtomicBool,
}

/// Reads interleaved little-endian f32 frames of the stretched second track from `input` (`rate` frames per
/// second), applies `edit` and writes interleaved f32 to `output`: output frame `n` is the sum over segments of
/// gain(n / rate) times source frame `n + round(offset * rate)`, plus fill_gain(n / rate) times frame `n` of
/// `original` (the original track, not stretched; without it the fills are silent), times the gain of `drc` at
/// that time (the compressor and gain of the original's fills, advanced from the start of the original as the
/// output advances; without it only `edit.original_fx`'s static gain applies). The output ends where the
/// source ends in the last segment. Returns the number of frames written.
pub fn render<R: Read, W: Write>(
    edit: &Edit,
    rate: u32,
    channels: usize,
    input: R,
    original: Option<Box<dyn Read + Send>>,
    mut drc: Option<&mut crate::drc::GainCurve>,
    output: &mut W,
    progress: &Progress,
) -> io::Result<u64> {
    assert!(channels > 0 && rate > 0 && edit.offsets.len() == edit.cuts.len() + 1);
    let rate_f = rate as f64;
    let joins = edit.joins();
    let delays: Vec<i64> = edit.offsets.iter().map(|o| (o * rate_f).round() as i64).collect();
    let ranges: Vec<(f64, f64)> = (0..edit.len()).map(|k| edit.active_range(k)).collect();
    let fills: Vec<&Join> = joins.iter().filter(|j| j.fill_range().is_some()).collect();
    let last_delay = *delays.last().unwrap();
    let mut src = Window::new(input, channels);
    let mut orig = original.map(|r| Window::new(r, channels));
    let block = 4096i64;
    let mut frame = vec![0f32; channels];
    let mut bytes: Vec<u8> = Vec::with_capacity(block as usize * channels * 4);
    let mut n = 0i64;
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let mut end = n + block;
        // The segments that can be heard in this block (with a little margin for rounding).
        let (t0, t1) = ((n - 2) as f64 / rate_f, (end + 2) as f64 / rate_f);
        let cands: Vec<usize> = (0..ranges.len()).filter(|&k| ranges[k].0 <= t1 && ranges[k].1 >= t0).collect();
        // The fills that can be heard in this block.
        let block_fills: Vec<&Join> = fills.iter().copied().filter(|j| j.fill_range().is_some_and(|r| r.0 <= t1 && r.1 >= t0)).collect();
        let need = cands.iter().map(|&k| end + delays[k]).max().unwrap_or(i64::MIN);
        src.fill(need.max(0) + 1)?;
        // The original is read along with the output (and dropped unheard) until the last fill is over.
        let orig_needed = fills.iter().any(|j| j.fill_range().is_some_and(|r| r.1 >= t0));
        if let Some(o) = orig.as_mut().filter(|_| orig_needed) {
            o.fill(end + 1)?;
        }
        if let Some(len) = src.len() {
            let total = (len - last_delay).max(0);
            end = end.min(total);
            if n >= total {
                break;
            }
        }
        bytes.clear();
        while n < end {
            let t = n as f64 / rate_f;
            frame.fill(0.0);
            for &k in &cands {
                let g = Edit::gain_in(&joins, k, t);
                if g > 0.0 {
                    src.add(n + delays[k], g as f32, &mut frame);
                }
            }
            if let Some(o) = &orig {
                let g: f64 = block_fills.iter().map(|j| j.fill_gain(t)).sum();
                if g > 0.0 {
                    let fx = match drc.as_mut() {
                        Some(c) => c.gain_at(t),
                        None => edit.original_fx.static_gain(),
                    };
                    o.add(n, g as f32 * fx, &mut frame);
                }
            }
            for s in &frame {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
            n += 1;
        }
        output.write_all(&bytes)?;
        progress.frames.store(n as u64, Ordering::Relaxed);
        // Keep what this or a later segment can still read: from its start, or from here if it already plays.
        let t_now = (n - 2) as f64 / rate_f;
        let keep = (0..ranges.len())
            .filter(|&k| ranges[k].1 >= t_now)
            .map(|k| n.max((ranges[k].0 * rate_f).floor() as i64) + delays[k])
            .min()
            .unwrap_or(n);
        src.discard_before(keep - 2);
        if let Some(o) = orig.as_mut() {
            o.discard_before(n - 2);
        }
    }
    output.flush()?;
    Ok(n as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000;

    fn edit(cuts: &[f64], offsets: &[f64]) -> Edit {
        Edit { cuts: cuts.to_vec(), offsets: offsets.to_vec(), gaps: vec![GapFill::default(); cuts.len()], original_fx: OriginalFx::default() }
    }

    fn filled(cuts: &[f64], offsets: &[f64], fill: GapFill) -> Edit {
        Edit { gaps: vec![fill; cuts.len()], ..edit(cuts, offsets) }
    }

    fn run(edit: &Edit, rate: u32, src: &[f32]) -> Vec<f32> {
        let bytes: Vec<u8> = src.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut out = Vec::new();
        render(edit, rate, 1, &bytes[..], None, None, &mut out, &Progress::default()).unwrap();
        out.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    }

    /// Like `run`, with the original track as a second reader.
    fn run_with_original(edit: &Edit, rate: u32, src: &[f32], original: &[f32]) -> Vec<f32> {
        let bytes: Vec<u8> = src.iter().flat_map(|s| s.to_le_bytes()).collect();
        let orig: Vec<u8> = original.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut out = Vec::new();
        render(edit, rate, 1, &bytes[..], Some(Box::new(io::Cursor::new(orig))), None, &mut out, &Progress::default()).unwrap();
        out.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    }

    /// Source sample i has the value i + 1, so the output shows where each frame was read from (silence is 0).
    fn ramp(n: usize) -> Vec<f32> {
        (0..n).map(|i| i as f32 + 1.0).collect()
    }

    fn near(a: f32, b: f64, what: &str) {
        assert!((a as f64 - b).abs() < 1e-3, "{what}: {a} vs {b}");
    }

    #[test]
    fn no_cuts_copies_everything() {
        assert_eq!(run(&Edit::new(0.0), RATE, &ramp(50)), ramp(50));
    }

    #[test]
    fn positive_offset_at_start_cuts_the_beginning() {
        let out = run(&Edit::new(0.010), RATE, &ramp(50));
        assert_eq!(out, ramp(50)[10..]);
    }

    #[test]
    fn negative_offset_at_start_adds_silence() {
        let out = run(&Edit::new(-0.005), RATE, &ramp(20));
        assert_eq!(out.len(), 25);
        assert!(out[..5].iter().all(|s| *s == 0.0));
        assert_eq!(out[5..], ramp(20)[..]);
    }

    #[test]
    fn seamless_cut_is_an_exact_copy() {
        let e = edit(&[0.030, 0.060], &[0.005, 0.005, 0.005]);
        assert!(e.joins().iter().all(|j| j.kind == JoinKind::Seamless));
        assert_eq!(run(&e, RATE, &ramp(100)), ramp(100)[5..]);
    }

    #[test]
    fn gap_fades_out_is_silent_and_fades_in() {
        // B starts 10 ms after A ends: A ends at 50 ms, B (offset -10 ms) starts at 60 ms.
        let e = edit(&[0.050], &[0.0, -0.010]);
        let j = e.joins()[0];
        assert_eq!(j.kind, JoinKind::Gap);
        let out = run(&e, RATE, &ramp(120));
        assert_eq!(out.len(), 130);
        for i in 0..45 {
            assert_eq!(out[i], i as f32 + 1.0, "A at {i}");
        }
        for i in 45..50 {
            let x = (i as f64 / 1000.0 - 0.045) / 0.005 * std::f64::consts::FRAC_PI_2;
            near(out[i], (i as f64 + 1.0) * x.cos(), "fade out");
        }
        for i in 50..60 {
            near(out[i], 0.0, "silence");
        }
        for i in 60..65 {
            let x = (i as f64 / 1000.0 - 0.060) / 0.005 * std::f64::consts::FRAC_PI_2;
            near(out[i], (i as f64 - 10.0 + 1.0) * x.sin(), "fade in");
        }
        for i in 65..130 {
            assert_eq!(out[i], i as f32 - 10.0 + 1.0, "B at {i}");
        }
    }

    #[test]
    fn silence_with_custom_fade_lengths() {
        // A ends at 500 ms, B starts at 600 ms.
        let fill = GapFill { fade: 0.020, ..GapFill::default() };
        let e = filled(&[0.5], &[0.0, -0.1], fill);
        let j = e.joins()[0];
        assert!((j.a_fade.1 - j.a_fade.0 - 0.020).abs() < 1e-12 && (j.b_fade.1 - j.b_fade.0 - 0.020).abs() < 1e-12);
        let out = run(&e, RATE, &ramp(1000));
        assert_eq!(out.len(), 1100);
        for i in 0..480 {
            assert_eq!(out[i], i as f32 + 1.0, "A at {i}");
        }
        for i in 480..500 {
            let x = (i as f64 / 1000.0 - 0.480) / 0.020 * std::f64::consts::FRAC_PI_2;
            near(out[i], (i as f64 + 1.0) * x.cos(), "fade out");
        }
        for i in 501..600 {
            near(out[i], 0.0, "silence");
        }
        for i in 600..620 {
            let x = (i as f64 / 1000.0 - 0.600) / 0.020 * std::f64::consts::FRAC_PI_2;
            near(out[i], (i as f64 - 100.0 + 1.0) * x.sin(), "fade in");
        }
        for i in 621..1100 {
            assert_eq!(out[i], i as f32 - 100.0 + 1.0, "B at {i}");
        }
        // 0 ms: a hard cut.
        let e = filled(&[0.5], &[0.0, -0.1], GapFill { fade: 0.0, ..GapFill::default() });
        let out = run(&e, RATE, &ramp(1000));
        assert_eq!(out[499], 500.0);
        assert_eq!(out[500], 0.0);
        assert_eq!(out[599], 0.0);
        assert_eq!(out[601], 502.0);
        assert_eq!(out[602], 503.0);
        // The settings of an overlap or a seamless join are not used.
        let e = filled(&[0.5], &[0.0, 0.1], GapFill { fade: 0.0, ..GapFill::default() });
        assert_eq!(e.joins()[0].kind, JoinKind::Overlap);
        assert_eq!(e.joins()[0].a_fade, (0.4, 0.5));
    }

    #[test]
    fn repeat_replays_the_audio_before_the_gap() {
        // A ends at 50 ms, B starts at 60 ms: B is extended to the left and replays A's last 10 ms from 50 ms on.
        let e = filled(&[0.050], &[0.0, -0.010], GapFill { mode: GapMode::Repeat, ..GapFill::default() });
        let j = e.joins()[0];
        assert_eq!(j.kind, JoinKind::Gap);
        assert!((j.a_fade.0 - 0.0475).abs() < 1e-12 && (j.a_fade.1 - 0.0525).abs() < 1e-12, "{:?}", j.a_fade);
        let out = run(&e, RATE, &ramp(120));
        assert_eq!(out.len(), 130);
        for i in 0..47 {
            assert_eq!(out[i], i as f32 + 1.0, "A at {i}");
        }
        for i in 48..=52 {
            let x = (i as f64 / 1000.0 - 0.0475) / 0.005 * std::f64::consts::FRAC_PI_2;
            near(out[i], (i as f64 + 1.0) * x.cos() + (i as f64 - 9.0) * x.sin(), "crossfade");
        }
        // Everything after the crossfade is B, also where the gap was: frames 40..50 of the source again.
        for i in 53..130 {
            assert_eq!(out[i], i as f32 - 9.0, "B at {i}");
        }
        assert_eq!(out[55], 46.0);
        assert!(out.iter().all(|s| *s != 0.0));
        assert_eq!(e.fill_gain(0.055), 0.0);
        let mut g = Vec::new();
        e.gains(0.055, &mut g);
        assert_eq!(g, vec![(1, 1.0)]);
    }

    #[test]
    fn original_fills_the_gap_with_crossfades() {
        // A ends at 8 s, B starts at 9 s; 200 ms crossfades: the fill is heard from 7.8 s to 9.2 s.
        let fill = GapFill { mode: GapMode::Original, crossfade: 0.2, ..GapFill::default() };
        let e = filled(&[8.0], &[0.0, -1.0], fill);
        let j = e.joins()[0];
        assert_eq!(j.mode, GapMode::Original);
        assert_eq!(j.fill_range(), Some((7.8, 9.2)));
        let heard = (0..12_000).filter(|i| e.fill_gain(*i as f64 / 1000.0) > 0.0).count();
        assert!((heard as f64 / 1000.0 - 1.4).abs() < 0.003, "{heard}");
        assert_eq!(e.fill_gain(7.79), 0.0);
        assert!(e.fill_gain(7.81) > 0.0 && e.fill_gain(9.19) > 0.0);
        assert_eq!(e.fill_gain(9.21), 0.0);
        for t in [8.0, 8.5, 9.0] {
            assert_eq!(e.fill_gain(t), 1.0, "{t}");
        }
        // The segments fade as the fill rises: equal power.
        let mut g = Vec::new();
        e.gains(7.9, &mut g);
        let (a, f) = (g[0].1 as f64, e.fill_gain(7.9) as f64);
        assert!((a * a + f * f - 1.0).abs() < 1e-5);

        // Export: a silent second track and a constant original (over several blocks).
        let second = vec![0f32; 20_000];
        let original = vec![0.25f32; 30_000];
        let out = run_with_original(&e, RATE, &second, &original);
        assert_eq!(out.len(), 21_000);
        for i in (0..7_790).chain(9_210..21_000) {
            assert_eq!(out[i], 0.0, "outside at {i}");
        }
        for i in 8_000..=9_000 {
            assert_eq!(out[i], 0.25, "fill at {i}");
        }
        for i in 7_800..8_000 {
            let x = (i as f64 / 1000.0 - 7.8) / 0.2 * std::f64::consts::FRAC_PI_2;
            near(out[i], 0.25 * x.sin(), "fill in");
        }
        for i in 9_000..9_200 {
            let x = (i as f64 / 1000.0 - 9.0) / 0.2 * std::f64::consts::FRAC_PI_2;
            near(out[i], 0.25 * x.cos(), "fill out");
        }
        // Without an original the fill is silent.
        assert!(run(&e, RATE, &second).iter().all(|s| *s == 0.0));
        // The second track plays on both sides of the fill.
        let ones = vec![1f32; 20_000];
        let out = run_with_original(&e, RATE, &ones, &original);
        assert_eq!(out[100], 1.0);
        assert_eq!(out[15_000], 1.0);
        assert_eq!(out[8_500], 0.25);
    }

    #[test]
    fn overlap_crossfades_over_the_whole_overlap() {
        // A ends at 50 ms, B (offset +10 ms) starts at 40 ms.
        let e = edit(&[0.050], &[0.0, 0.010]);
        assert_eq!(e.joins()[0].a_fade, (e.joins()[0].s, e.joins()[0].e));
        let out = run(&e, RATE, &ramp(120));
        assert_eq!(out.len(), 110);
        for i in 0..40 {
            assert_eq!(out[i], i as f32 + 1.0, "A at {i}");
        }
        for i in 40..50 {
            let x = (i as f64 / 1000.0 - 0.040) / 0.010 * std::f64::consts::FRAC_PI_2;
            near(out[i], (i as f64 + 1.0) * x.cos() + (i as f64 + 11.0) * x.sin(), "crossfade");
        }
        for i in 50..110 {
            assert_eq!(out[i], i as f32 + 11.0, "B at {i}");
        }
    }

    #[test]
    fn short_overlap_is_widened_to_5_ms() {
        // A ends at 50 ms, B (offset +2 ms) starts at 48 ms: crossfade 46.5 ms .. 51.5 ms.
        let e = edit(&[0.050], &[0.0, 0.002]);
        let j = e.joins()[0];
        assert!((j.a_fade.0 - 0.0465).abs() < 1e-12 && (j.a_fade.1 - 0.0515).abs() < 1e-12, "{:?}", j.a_fade);
        let out = run(&e, RATE, &ramp(120));
        for i in 0..=46 {
            assert_eq!(out[i], i as f32 + 1.0, "A at {i}");
        }
        for i in 47..=51 {
            let x = (i as f64 / 1000.0 - 0.0465) / 0.005 * std::f64::consts::FRAC_PI_2;
            near(out[i], (i as f64 + 1.0) * x.cos() + (i as f64 + 3.0) * x.sin(), "crossfade");
        }
        for i in 52..118 {
            assert_eq!(out[i], i as f32 + 3.0, "B at {i}");
        }
    }

    #[test]
    fn constant_signal_through_a_crossfade_stays_in_range() {
        for offset in [0.020, 0.002] {
            let src = vec![0.5f32; 400];
            let e = edit(&[0.1], &[0.0, offset]);
            let out = run(&e, RATE, &src);
            assert_eq!(out.len(), 400 - (offset * 1000.0) as usize);
            for (i, s) in out.iter().enumerate() {
                assert!(*s >= 0.5 - 1e-6 && *s <= 0.5 * 2f32.sqrt() + 1e-6, "offset {offset}, frame {i}: {s}");
            }
        }
    }

    #[test]
    fn fades_never_exceed_half_a_segment() {
        // The middle segment is 6 ms long; its fades are 3 ms.
        let e = edit(&[0.050, 0.056], &[0.0, -0.010, -0.020]);
        let joins = e.joins();
        assert!((joins[0].b_fade.1 - joins[0].b_fade.0 - 0.003).abs() < 1e-12);
        assert!((joins[1].a_fade.1 - joins[1].a_fade.0 - 0.003).abs() < 1e-12);
    }

    #[test]
    fn split_remove_locate_and_active_at() {
        let mut e = Edit::new(0.1);
        assert_eq!(e.split(1.0, 0.010, GapFill::default()), Ok(0));
        assert_eq!(e.cuts, vec![1.1]);
        assert_eq!(e.offsets, vec![0.1, 0.1]);
        assert_eq!(e.split(1.005, 0.010, GapFill::default()), Err("Too close to another cut."));
        // Move the right segment: a gap of 0.5 s (B starts at 1.5).
        e.offsets[1] = -0.4;
        assert_eq!(e.locate(0.5), Place::Inside(0));
        assert_eq!(e.locate(1.2), Place::Gap { before: 0, after: 1 });
        assert_eq!(e.locate(1.6), Place::Inside(1));
        assert_eq!(e.active_at(1.2), 1);
        assert_eq!(e.span(0), (f64::NEG_INFINITY, 1.0));
        assert_eq!(e.span(1), (1.5, f64::INFINITY));
        assert_eq!(e.split(1.2, 0.010, GapFill::default()), Err("Click inside a segment, not in a gap or overlap."));
        assert_eq!(e.split(2.0, 0.010, GapFill::default()), Ok(1));
        assert_eq!(e.cuts, vec![1.1, 1.6]);
        assert_eq!(e.offsets, vec![0.1, -0.4, -0.4]);
        assert_eq!(e.gaps.len(), 2);
        // Overlap: move the last segment 1 s earlier on the timeline.
        e.offsets[2] = 0.6;
        let j = e.join(1);
        assert_eq!(j.kind, JoinKind::Overlap);
        assert!(matches!(e.locate((j.s + j.e) / 2.0), Place::Overlap { before: 1, after: 2 }));
        e.remove_cut(0);
        assert_eq!(e.cuts, vec![1.6]);
        assert_eq!(e.offsets, vec![0.1, 0.6]);
        e.remove_cut(0);
        assert_eq!(e, Edit::new(0.1));
    }

    #[test]
    fn gains_lists_the_audible_segments() {
        let e = edit(&[0.050, 0.100, 0.150], &[0.0, 0.0, -0.010, 0.010]);
        let mut g = Vec::new();
        e.gains(0.020, &mut g);
        assert_eq!(g, vec![(0, 1.0)]);
        e.gains(0.075, &mut g);
        assert_eq!(g, vec![(1, 1.0)]);
        // Gap 0.100 .. 0.110 (cut 0.100): silent in the middle, fading at the edges.
        e.gains(0.105, &mut g);
        assert!(g.is_empty(), "{g:?}");
        e.gains(0.098, &mut g);
        assert_eq!(g.len(), 1);
        assert!(g[0].0 == 1 && g[0].1 < 1.0 && g[0].1 > 0.0);
        // Overlap 0.140 .. 0.150.
        e.gains(0.145, &mut g);
        assert_eq!(g.iter().map(|x| x.0).collect::<Vec<_>>(), vec![2, 3]);
        let sum: f32 = g.iter().map(|x| x.1 * x.1).sum();
        assert!((sum - 1.0).abs() < 1e-5, "equal power: {sum}");
    }

    #[test]
    fn long_inputs_are_streamed() {
        let n = 3_000_000usize;
        let rate = 48_000u32;
        let src = ramp(n);
        let e = edit(&[10.0, 20.0, 40.0], &[0.0, 1.0, -0.5, 0.25]);
        let out = run(&e, rate, &src);
        assert_eq!(out.len() as i64, n as i64 - 12_000);
        let delays = [0i64, 48_000, -24_000, 12_000];
        let joins = e.joins();
        // Far from the joins every frame comes from frame + delay of its segment.
        for (i, s) in out.iter().enumerate().step_by(997) {
            let t = i as f64 / rate as f64;
            if joins.iter().any(|j| t > j.a_fade.0.min(j.s) - 0.01 && t < j.a_fade.1.max(j.s) + 0.01) {
                continue;
            }
            let Place::Inside(k) = e.locate(t) else { panic!("frame {i}") };
            let from = i as i64 + delays[k];
            let want = if from >= 0 && (from as usize) < n { src[from as usize] } else { 0.0 };
            assert_eq!(*s, want, "frame {i}");
        }
    }
}
