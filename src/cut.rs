//! The cut model of the second track and the cutting engine of the export.
//!
//! Timeline time `t` is the time on the original (the output time of the
//! export). `u` is the time on the second track after stretching; the track
//! is read at `u` (Untouched) or `u * ratio` (Resample, Time-stretch), with
//! `u = t + offset`.
//!
//! Cuts (positions in `u`, strictly increasing) split the second track into
//! segments. Every segment has its own offset, so it can be moved on the
//! timeline without moving the others (no ripple).
//!
//! A join between two segments has two positions in `u`: where the left segment ends (`cuts[j]`) and where the
//! right one starts (`resume[j]`, `resume[j] >= cuts[j]`). They are equal for an ordinary cut. When they differ
//! the audio between them was removed ([`Edit::delete_segment`]) and is never played. `head` is where the first
//! segment starts and `tail` where the last one ends (`None`: the start / end of the track); outside them there
//! is silence, with a [`FADE`] at both. Invariant: `head < cuts[0]`, `cuts[j] <= resume[j] < cuts[j + 1]`,
//! `resume.last() < tail` (with no cuts `head < tail`).
//!
//! On the timeline the end of the left segment (`e = cuts[j] - offsets[j]`) and the start of the right one
//! (`s = resume[j] - offsets[j + 1]`) decide what happens:
//!
//! - `s == e` and nothing removed: the same continuous audio, no fade ([`JoinKind::Seamless`]).
//! - `s == e` with removed audio: [`JoinKind::Joined`], a plain hard cut at `e`, like a seamless one: no
//!   crossfade; every sample before `e` is the left piece's, every sample from `e` on the right piece's.
//! - `s > e` (gap): filled by the cut's [`GapFill`]: silence (the left segment fades out before
//!   `e`, the right one fades in after `s`), a repeat (a copy of the second track's audio before the
//!   cut plays from `e - a` to `s + b`, crossfaded in over `(e - a, e)` and out over `(s, s + b)` like the
//!   original's fill; the segments never play past their cuts; with `N` repeats the covered range is filled by
//!   `N` copies of the last `L` seconds before the cut, `L = (a + gap + b + (N - 1) * w) / N`, neighbouring copies
//!   crossfaded over `w`, see [`RepeatCopies`]) or the original track (crossfaded in before `e` and out after `s`).
//! - `s < e` (overlap): equal-power crossfade over the whole overlap, which is
//!   widened to 5 ms around its middle when it is shorter.
//!
//! The output at `t` is the sum over voices of gain(t) times the second track read with the voice's offset
//! (a voice is a segment or one copy of a repeat gap, see [`Voice`]), plus fill_gain(t) times the original track.

pub use crate::drc::OriginalFx;
use crate::i18n::tr;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The shortest crossfade at overlaps (shorter overlaps are widened to this), in seconds.
pub const FADE: f64 = 0.005;

/// Default length of Silence's fades and of Repeat's crossfade, in seconds.
pub const GAP_FADE: f64 = 0.010;

/// The most repeats a gap can have.
pub const MAX_REPEATS: u32 = 100;

/// Offsets closer than this (seconds) are the same offset.
pub(crate) const SAME: f64 = 1e-9;

/// What fills a gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GapMode {
    /// A copy of the second track's audio before the gap plays in it, crossfaded with both segments.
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
    /// Repeat: crossfade length at both ends of the copy of the audio before the gap (0..=2).
    pub repeat_crossfade: f64,
    /// Repeat: how many times the copied audio plays in the gap (1..=[`MAX_REPEATS`]). What is used is
    /// limited by [`Edit::max_repeats`] without changing this value.
    pub repeats: u32,
}

impl Default for GapFill {
    fn default() -> Self {
        Self { mode: GapMode::Silence, fade: GAP_FADE, crossfade: 0.2, repeat_crossfade: GAP_FADE, repeats: 1 }
    }
}

/// The most repeats a gap allows so that the crossfades do not overlap: `span` is `a + gap + b` (the range the
/// copies cover), `w` the crossfade. The copies are `L = (span + (N - 1) * w) / N` long and need `L >= 2 * w`, so
/// `N <= span / w - 1`. At least 1, at most [`MAX_REPEATS`]; without a crossfade only [`MAX_REPEATS`] limits.
pub fn repeat_limit(span: f64, w: f64) -> u32 {
    if w <= 0.0 {
        return MAX_REPEATS;
    }
    ((span / w - 1.0 + 1e-9).floor().max(1.0)).min(MAX_REPEATS as f64) as u32
}

/// The cuts of the second track and the offset of every segment.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    /// Where segment `j` ends, in `u`, strictly increasing.
    pub cuts: Vec<f64>,
    /// Where segment `j + 1` starts, in `u` (`cuts.len()` entries, `resume[j] >= cuts[j]`; the audio in between was
    /// removed and is not played).
    pub resume: Vec<f64>,
    /// Where the first segment starts, in `u` (`None`: at the start of the track).
    pub head: Option<f64>,
    /// Where the last segment ends, in `u` (`None`: at the end of the track).
    pub tail: Option<f64>,
    /// Offset of each segment (`cuts.len() + 1` entries): segment `k` is read at `t + offsets[k]`.
    pub offsets: Vec<f64>,
    /// How each cut is filled when its join is a gap (`cuts.len()` entries).
    pub gaps: Vec<GapFill>,
    /// Gain and compressor of the original (heard when it plays; used for every original fill, also in the export).
    pub original_fx: OriginalFx,
    /// Pitch shift of the second track in cents (see `pitch`): heard, drawn and exported in Resample and Untouched mode only.
    pub pitch_cents: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinKind {
    Seamless,
    /// The ends meet on the timeline but audio between them was removed: a plain hard cut, no crossfade.
    Joined,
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
    /// Repeat: the copies of the audio before the gap; `None` otherwise. They are heard over
    /// `fill_in.0 .. fill_out.1` (the first rises over `fill_in`, the last falls over `fill_out`).
    pub repeat: Option<RepeatCopies>,
}

/// The copies a repeat gap plays: `count` copies of the same audio (the last `len` seconds before the cut), copy `i`
/// starting at `start + i * step` on the timeline. Neighbours overlap by the crossfade `mid` (`step = len - mid`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RepeatCopies {
    /// Index of the cut.
    pub cut: usize,
    /// Where the first copy starts on the timeline (`e - a`).
    pub start: f64,
    /// Length of every copy.
    pub len: f64,
    /// Distance between the starts of neighbouring copies.
    pub step: f64,
    pub count: usize,
    /// The first copy rises over this long.
    pub rise: f64,
    /// The crossfade between copies (the other copies rise and fall over it).
    pub mid: f64,
    /// The last copy falls over this long.
    pub fall: f64,
    /// Where every copy starts reading, in `u` (the cut minus `len`).
    pub src: f64,
    /// Where the last copy ends (`s + b`, the same value as the gap's `fill_out.1`).
    pub end: f64,
}

impl RepeatCopies {
    /// Where copy `i` starts on the timeline.
    pub fn copy_start(&self, i: usize) -> f64 {
        self.start + i as f64 * self.step
    }

    /// The timeline range copy `i` is heard in.
    /// A copy ends where the next one starts plus the crossfade (the same expression, so with no crossfade the
    /// copies meet exactly), the last one at `end`.
    pub fn copy_range(&self, i: usize) -> (f64, f64) {
        let hi = if i + 1 < self.count { self.copy_start(i + 1) + self.mid } else { self.end };
        (self.copy_start(i), hi)
    }

    /// The offset copy `i` is read with (`t + offset`): at its start it reads `src`.
    pub fn offset(&self, i: usize) -> f64 {
        self.src - self.copy_start(i)
    }

    /// Gain of copy `i` at `t`: equal-power ramps at both ends.
    pub fn gain(&self, i: usize, t: f64) -> f64 {
        let (lo, hi) = self.copy_range(i);
        let rise = if i == 0 { self.rise } else { self.mid };
        let fall = if i + 1 == self.count { self.fall } else { self.mid };
        ramp(t, (lo, lo + rise), true) * ramp(t, (hi - fall, hi), false)
    }

    /// The copies that can be heard somewhere in `[t0, t1]`, by index arithmetic.
    pub fn copies_in(&self, t0: f64, t1: f64) -> impl Iterator<Item = usize> {
        let r = *self;
        let (lo, hi) = if r.count < 2 || r.step <= 0.0 {
            (0, r.count)
        } else {
            let n = r.count as f64;
            let lo = ((t0 - r.start - r.len) / r.step).floor() - 1.0;
            let hi = ((t1 - r.start) / r.step).floor() + 2.0;
            (lo.clamp(0.0, n) as usize, hi.clamp(0.0, n) as usize)
        };
        (lo..hi).filter(move |&i| {
            let c = r.copy_range(i);
            c.0 <= t1 && c.1 >= t0
        })
    }

    /// The copies that can be heard at `t`.
    pub fn copies_at(&self, t: f64) -> impl Iterator<Item = usize> {
        self.copies_in(t, t)
    }
}

/// Something that plays a part of the second track: a segment, or the copy of a repeat gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    Segment(usize),
    /// Copy number `copy` of the repeat at cut `cut`.
    Repeat { cut: usize, copy: usize },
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
            JoinKind::Seamless | JoinKind::Joined => if t < self.e { 1.0 } else { 0.0 },
            _ => ramp(t, self.a_fade, false),
        }
    }

    /// Gain of the right segment's side of this join.
    pub fn in_gain(&self, t: f64) -> f64 {
        match self.kind {
            JoinKind::Seamless | JoinKind::Joined => if t >= self.e { 1.0 } else { 0.0 },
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

    /// The timeline range in which the repeat copies can be heard, if this gap has any.
    pub fn repeat_range(&self) -> Option<(f64, f64)> {
        self.repeat.map(|_| (self.fill_in.0, self.fill_out.1))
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
            JoinKind::Seamless | JoinKind::Joined => self.e,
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
        Self { cuts: Vec::new(), resume: Vec::new(), head: None, tail: None, offsets: vec![offset], gaps: Vec::new(), original_fx: OriginalFx::default(), pitch_cents: 0.0 }
    }

    /// Whether any audio was removed (a segment was deleted): a join with `resume > cuts`, a `head` or a `tail`.
    pub fn has_removed(&self) -> bool {
        self.head.is_some() || self.tail.is_some() || self.cuts.iter().zip(&self.resume).any(|(c, r)| r > c)
    }

    /// Where segment `k` starts in `u` (`None`: at the start of the track).
    pub fn start_u(&self, k: usize) -> Option<f64> {
        if k == 0 { self.head } else { Some(self.resume[k - 1]) }
    }

    /// Where segment `k` ends in `u` (`None`: at the end of the track).
    pub fn end_u(&self, k: usize) -> Option<f64> {
        if k < self.cuts.len() { Some(self.cuts[k]) } else { self.tail }
    }

    /// Number of segments.
    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    /// Timeline range of segment `k`: `[u_lo - offset, u_hi - offset)`, infinite at the ends.
    pub fn span(&self, k: usize) -> (f64, f64) {
        let lo = self.start_u(k).map_or(f64::NEG_INFINITY, |u| u - self.offsets[k]);
        let hi = self.end_u(k).map_or(f64::INFINITY, |u| u - self.offsets[k]);
        (lo, hi)
    }

    /// The timeline range over which the first segment fades in at `head` (`None` without a head).
    pub fn head_fade(&self) -> Option<(f64, f64)> {
        let lo = self.span(0).0;
        lo.is_finite().then(|| (lo, lo + FADE.min(self.fade_length(0) / 2.0)))
    }

    /// The timeline range over which the last segment fades out at `tail` (`None` without a tail).
    pub fn tail_fade(&self) -> Option<(f64, f64)> {
        let last = self.len() - 1;
        let hi = self.span(last).1;
        hi.is_finite().then(|| (hi - FADE.min(self.fade_length(last) / 2.0), hi))
    }

    /// Gain of the fade in at `head` at `t` (1 without a head).
    pub fn head_gain(&self, t: f64) -> f64 {
        self.head_fade().map_or(1.0, |f| ramp(t, f, true))
    }

    /// Gain of the fade out at `tail` at `t` (1 without a tail).
    pub fn tail_gain(&self, t: f64) -> f64 {
        self.tail_fade().map_or(1.0, |f| ramp(t, f, false))
    }

    /// Whether timeline time `t` is before the head or after the tail (silence, no segment).
    pub fn outside(&self, t: f64) -> bool {
        t < self.span(0).0 || t >= self.span(self.len() - 1).1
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
        let s = self.resume[j] - self.offsets[j + 1];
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
            repeat: None,
        };
        let (len_a, len_b) = (self.fade_length(j), self.fade_length(j + 1));
        if (s - e).abs() <= SAME {
            if self.resume[j] > c {
                // Removed audio between the two pieces: a plain hard cut at `e` (no crossfade).
                return Join { s: e, fill_in: (e, e), fill_out: (e, e), ..plain(JoinKind::Joined, (e, e), (e, e)) };
            }
            return Join { s: e, fill_out: (e, e), ..plain(JoinKind::Seamless, (e, e), (e, e)) };
        }
        if s > e {
            let fill = self.gaps.get(j).copied().unwrap_or_default();
            let w = match fill.mode {
                GapMode::Silence => fill.fade.clamp(0.0, 0.5),
                GapMode::Original => fill.crossfade.clamp(0.0, 2.0),
                GapMode::Repeat => fill.repeat_crossfade.clamp(0.0, 2.0),
            };
            let (a, b) = (w.min(len_a / 2.0), w.min(len_b / 2.0));
            let mut join = Join { mode: fill.mode, ..plain(JoinKind::Gap, (e - a, e), (s, s + b)) };
            if fill.mode != GapMode::Silence {
                join.fill_in = join.a_fade;
                join.fill_out = join.b_fade;
            }
            join.has_fill = fill.mode == GapMode::Original;
            if fill.mode == GapMode::Repeat {
                // The copies cover `e - a .. s + b`; every copy is the last `len` seconds before the cut.
                let span = a + (s - e) + b;
                let count = fill.repeats.clamp(1, MAX_REPEATS).min(repeat_limit(span, w)).max(1);
                let len = (span + (count - 1) as f64 * w) / count as f64;
                join.repeat = Some(RepeatCopies {
                    cut: j,
                    start: e - a,
                    len,
                    step: len - w,
                    count: count as usize,
                    rise: a,
                    mid: w,
                    fall: b,
                    src: c - len,
                    end: s + b,
                });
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

    /// The most repeats the gap at cut `j` can have with `fill`'s crossfade so that the crossfades do not overlap
    /// (see [`repeat_limit`]); [`MAX_REPEATS`] when the join is not a gap now.
    pub fn max_repeats(&self, j: usize, fill: &GapFill) -> u32 {
        let (e, s) = (self.cuts[j] - self.offsets[j], self.resume[j] - self.offsets[j + 1]);
        if s <= e || (s - e).abs() <= SAME {
            return MAX_REPEATS;
        }
        let w = fill.repeat_crossfade.clamp(0.0, 2.0);
        let (len_a, len_b) = (self.fade_length(j), self.fade_length(j + 1));
        repeat_limit(w.min(len_a / 2.0) + (s - e) + w.min(len_b / 2.0), w)
    }

    /// Every join, for drawing and the export.
    pub fn joins(&self) -> Vec<Join> {
        (0..self.cuts.len()).map(|j| self.join(j)).collect()
    }

    /// Gain of segment `k` at timeline time `t`, from precomputed joins.
    fn gain_in(&self, joins: &[Join], k: usize, t: f64) -> f64 {
        let mut g = 1.0;
        match k.checked_sub(1).and_then(|j| joins.get(j)) {
            Some(j) => g *= j.in_gain(t),
            None if k == 0 => g *= self.head_gain(t),
            None => {}
        }
        match joins.get(k) {
            Some(j) => g *= j.out_gain(t),
            None => g *= self.tail_gain(t),
        }
        g
    }

    /// Gain of segment `k` at timeline time `t`: the product of its left and right join gains (at the ends the
    /// fades at `head` and `tail`).
    pub fn gain(&self, k: usize, t: f64) -> f64 {
        let mut g = 1.0;
        if k > 0 {
            g *= self.join(k - 1).in_gain(t);
        } else {
            g *= self.head_gain(t);
        }
        if k < self.cuts.len() {
            g *= self.join(k).out_gain(t);
        } else {
            g *= self.tail_gain(t);
        }
        g
    }

    /// The timeline range in which segment `k` can have a gain above 0.
    fn active_range(&self, k: usize) -> (f64, f64) {
        let lo = if k == 0 { self.head_fade().map_or(f64::NEG_INFINITY, |f| f.0) } else { self.join(k - 1).right_start() };
        let hi = if k < self.cuts.len() { self.join(k).left_end() } else { self.tail_fade().map_or(f64::INFINITY, |f| f.1) };
        (lo, hi)
    }

    /// The voices (segments and repeat copies) that can be heard somewhere in the timeline range `[t0, t1]`.
    pub fn voices_in(&self, t0: f64, t1: f64) -> Vec<Voice> {
        let segments = (0..self.len()).filter(|&k| {
            let (lo, hi) = self.active_range(k);
            lo <= t1 && hi >= t0
        });
        let mut voices: Vec<Voice> = segments.map(Voice::Segment).collect();
        for j in 0..self.cuts.len() {
            if let Some(r) = self.join(j).repeat {
                voices.extend(r.copies_in(t0, t1).map(|copy| Voice::Repeat { cut: j, copy }));
            }
        }
        voices
    }

    /// The timeline range in which a voice can be heard.
    pub fn voice_range(&self, v: Voice) -> (f64, f64) {
        match v {
            Voice::Segment(k) => self.active_range(k),
            Voice::Repeat { cut, copy } => self.join(cut).repeat.map_or((0.0, 0.0), |r| r.copy_range(copy)),
        }
    }

    /// The offset a voice is read with: it plays the second track at `t + offset` (before stretching).
    pub fn voice_offset(&self, v: Voice) -> f64 {
        match v {
            Voice::Segment(k) => self.offsets[k],
            Voice::Repeat { cut, copy } => self.join(cut).repeat.map_or(self.offsets[cut + 1], |r| r.offset(copy)),
        }
    }

    /// Gain of a voice at timeline time `t`.
    pub fn voice_gain(&self, v: Voice, t: f64) -> f64 {
        match v {
            Voice::Segment(k) => self.gain(k, t),
            Voice::Repeat { cut, copy } => self.join(cut).repeat.map_or(0.0, |r| r.gain(copy, t)),
        }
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

    /// All voices with a gain above 0 at `t`, with their gains. Looks only at the segments and joins
    /// around `t` (found by binary search), so it is cheap; overlaps that span more than
    /// three segments are not fully mixed.
    pub fn gains(&self, t: f64, out: &mut Vec<(Voice, f32)>) {
        out.clear();
        let k0 = self.near(t);
        for k in k0.saturating_sub(3)..(k0 + 4).min(self.len()) {
            let g = self.gain(k, t);
            if g > 0.0 {
                out.push((Voice::Segment(k), g as f32));
            }
        }
        for j in k0.saturating_sub(3)..(k0 + 3).min(self.cuts.len()) {
            if let Some(r) = self.join(j).repeat {
                for copy in r.copies_at(t) {
                    let g = r.gain(copy, t);
                    if g > 0.0 {
                        out.push((Voice::Repeat { cut: j, copy }, g as f32));
                    }
                }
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

    /// The timeline ranges where exactly one segment `k` is heard at gain 1 and nothing else: no original fill, no
    /// repeat copy, no fade at the head or tail, no crossfade or silence fade at a join. Ends are infinite where a
    /// segment reaches the end of the timeline; no other limits (track lengths, stretch) are applied.
    pub fn clean_ranges(&self) -> Vec<(f64, f64, usize)> {
        // Neither an original fill nor a repeat copy may be heard.
        let joins = self.joins();
        let mut fills: Vec<(f64, f64)> = joins.iter().filter_map(Join::fill_range).collect();
        fills.extend(joins.iter().filter_map(Join::repeat_range));
        let mut out = Vec::new();
        let mut gains = Vec::new();
        for k in 0..self.len() {
            // Removed audio is not part of any segment; the fades at the head and the tail are not clean either.
            let lo = if k == 0 { self.head_fade().map_or(f64::NEG_INFINITY, |f| f.1) } else { joins[k - 1].b_fade.1 };
            let hi = if k < self.cuts.len() { joins[k].a_fade.0 } else { self.tail_fade().map_or(f64::INFINITY, |f| f.0) };
            if hi <= lo {
                continue;
            }
            let mut ranges = vec![(lo, hi)];
            for &f in &fills {
                ranges = subtract_range(ranges, f);
            }
            for (a, b) in ranges {
                // Make sure nothing else is audible there (segments much shorter than their fades).
                let (ca, cb) = (a.max(-1e9), b.min(1e9));
                let clean = [ca + 1e-6, (ca + cb) / 2.0, cb - 1e-6].iter().all(|&t| {
                    self.gains(t, &mut gains);
                    gains.len() == 1 && gains[0].0 == Voice::Segment(k) && gains[0].1 >= 0.9999 && self.fill_gain(t) == 0.0
                });
                if clean && b > a {
                    out.push((a, b, k));
                }
            }
        }
        out
    }

    /// The timeline ranges where only an original fill is heard, at gain 1: inside every original fill from the end
    /// of its rising crossfade (`fill_in.1`) to the start of its falling one (`fill_out.0`), minus anything else
    /// that is audible there (another fill, a repeat copy, a segment). Only when the original's gain and compressor
    /// are neutral (0 dB, compressor off), else the fill is not the original's samples and there are none.
    pub fn fill_clean_ranges(&self) -> Vec<(f64, f64)> {
        let fx = self.original_fx;
        if fx.gain_db != 0.0 || fx.drc {
            return Vec::new();
        }
        let joins = self.joins();
        let mut out = Vec::new();
        let mut gains = Vec::new();
        for j in joins.iter().filter(|j| j.has_fill) {
            let mut ranges = vec![(j.fill_in.1, j.fill_out.0)];
            for o in joins.iter().filter(|o| o.index != j.index) {
                for f in [o.fill_range(), o.repeat_range()].into_iter().flatten() {
                    ranges = subtract_range(ranges, f);
                }
            }
            for (a, b) in ranges {
                if b <= a {
                    continue;
                }
                let clean = [a + 1e-6, (a + b) / 2.0, b - 1e-6].iter().all(|&t| {
                    self.gains(t, &mut gains);
                    gains.is_empty() && self.fill_gain(t) >= 0.9999
                });
                if clean {
                    out.push((a, b));
                }
            }
        }
        out
    }

    /// Cuts the segment at timeline time `t`; both halves keep its offset and the new cut gets `fill`
    /// for when it becomes a gap. Returns the index of the new cut.
    /// `min_dist` (seconds of `u`) is the smallest distance to another cut.
    pub fn split(&mut self, t: f64, min_dist: f64, fill: GapFill) -> Result<usize, &'static str> {
        let Place::Inside(k) = self.locate(t) else {
            return Err(tr("Click inside a segment, not in a gap or overlap."));
        };
        let u = t + self.offsets[k];
        let (start, end) = (self.start_u(k), self.end_u(k));
        if start.is_some_and(|s| u < s) || end.is_some_and(|e| u > e) {
            return Err(tr("Click inside a segment, not before the start or after the end."));
        }
        // The segment's own ends: the cut or resume point next to it, or the head or tail.
        let close = |c: Option<f64>| c.is_some_and(|c| (c - u).abs() < min_dist);
        if close(start) || close(end) {
            return Err(tr("Too close to another cut."));
        }
        self.cuts.insert(k, u);
        self.resume.insert(k, u);
        self.offsets.insert(k + 1, self.offsets[k]);
        self.gaps.insert(k, fill);
        Ok(k)
    }

    /// Removes cut `j`: the merged segment keeps the left segment's offset. Audio removed at the join comes back.
    pub fn remove_cut(&mut self, j: usize) {
        self.cuts.remove(j);
        self.resume.remove(j);
        self.offsets.remove(j + 1);
        self.gaps.remove(j);
    }

    /// Deletes segment `k`: its audio is removed from the second track and not played.
    ///
    /// - A middle segment: the end of its left neighbour and the start of its right one become one join (with
    ///   the left join's fill settings).
    /// - The first one: the next segment becomes the first, `head` is where it starts.
    /// - The last one: `tail` is where the one before it ends.
    ///
    /// Without `ripple` the other segments keep their place on the timeline (a gap is left). With it every segment
    /// after the deleted one moves earlier by its length (nothing to do for the last one).
    /// `source_end` is the end of the second track in `u` (infinite if unknown), for the length of a last segment
    /// without a tail. Returns the length of the deleted segment in `u`; not possible with only one segment.
    pub fn delete_segment(&mut self, k: usize, ripple: bool, source_end: f64) -> Result<f64, &'static str> {
        let n = self.len();
        if n < 2 {
            return Err(tr("The only segment cannot be deleted."));
        }
        if k >= n {
            return Err(tr("No segment here to delete."));
        }
        let start = self.start_u(k).unwrap_or(0.0).max(0.0);
        let end = self.end_u(k).unwrap_or(source_end);
        let length = (end - start).max(0.0);
        if k == 0 {
            self.head = Some(self.resume[0]);
            self.cuts.remove(0);
            self.resume.remove(0);
            self.gaps.remove(0);
            self.offsets.remove(0);
        } else if k == n - 1 {
            self.tail = self.cuts.last().copied();
            self.cuts.pop();
            self.resume.pop();
            self.gaps.pop();
            self.offsets.pop();
        } else {
            self.cuts.remove(k);
            self.resume.remove(k - 1);
            self.gaps.remove(k);
            self.offsets.remove(k);
        }
        if ripple && k < n - 1 {
            for o in &mut self.offsets[k..] {
                *o += length;
            }
        }
        Ok(length)
    }
}

/// `ranges` without `cut`.
fn subtract_range(ranges: Vec<(f64, f64)>, cut: (f64, f64)) -> Vec<(f64, f64)> {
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
/// source ends in the last segment (or the segment's `tail`, if that is earlier). Returns the number of frames written.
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
    // Every voice (segments, then every copy of the repeat gaps) with its delay in frames and its audible range.
    let mut voices: Vec<(Voice, i64, (f64, f64))> = (0..edit.len())
        .map(|k| (Voice::Segment(k), (edit.offsets[k] * rate_f).round() as i64, edit.active_range(k)))
        .collect();
    for (j, join) in joins.iter().enumerate() {
        if let Some(r) = join.repeat {
            for copy in 0..r.count {
                voices.push((Voice::Repeat { cut: j, copy }, (r.offset(copy) * rate_f).round() as i64, r.copy_range(copy)));
            }
        }
    }
    let last_delay = voices[edit.len() - 1].1;
    // The output ends where the last segment ends (at `tail`), if that is before the end of the source.
    let tail_frames = edit.tail.map(|t| (((t - edit.offsets[edit.len() - 1]) * rate_f) - 1e-6).ceil().max(0.0) as i64);
    let fills: Vec<&Join> = joins.iter().filter(|j| j.fill_range().is_some()).collect();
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
        if let Some(tn) = tail_frames {
            if n >= tn {
                // Read the rest of the source (the decoder must not see a closed pipe) and stop.
                while src.len().is_none() {
                    if progress.cancel.load(Ordering::Relaxed) {
                        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                    }
                    src.fill(src.end() + block)?;
                    src.discard_before(src.end());
                }
                break;
            }
            end = end.min(tn);
        }
        // The segments that can be heard in this block (with a little margin for rounding).
        let (t0, t1) = ((n - 2) as f64 / rate_f, (end + 2) as f64 / rate_f);
        let cands: Vec<&(Voice, i64, (f64, f64))> = voices.iter().filter(|v| v.2 .0 <= t1 && v.2 .1 >= t0).collect();
        // The fills that can be heard in this block.
        let block_fills: Vec<&Join> = fills.iter().copied().filter(|j| j.fill_range().is_some_and(|r| r.0 <= t1 && r.1 >= t0)).collect();
        let need = cands.iter().map(|v| end + v.1).max().unwrap_or(i64::MIN);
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
            for &&(voice, delay, _) in &cands {
                let g = match voice {
                    Voice::Segment(k) => edit.gain_in(&joins, k, t),
                    Voice::Repeat { cut, copy } => joins[cut].repeat.map_or(0.0, |r| r.gain(copy, t)),
                };
                if g > 0.0 {
                    src.add(n + delay, g as f32, &mut frame);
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
        let keep = voices
            .iter()
            .filter(|v| v.2 .1 >= t_now)
            .map(|v| n.max((v.2 .0 * rate_f).floor() as i64) + v.1)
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
        Edit { cuts: cuts.to_vec(), resume: cuts.to_vec(), head: None, tail: None, offsets: offsets.to_vec(), gaps: vec![GapFill::default(); cuts.len()], original_fx: OriginalFx::default(), pitch_cents: 0.0 }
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
        let e = filled(&[0.050], &[0.0, -0.010], GapFill { fade: 0.005, ..GapFill::default() });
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

    fn repeat(w: f64) -> GapFill {
        GapFill { mode: GapMode::Repeat, repeat_crossfade: w, ..GapFill::default() }
    }

    /// The output computed frame by frame from the voices (what `render` must produce), for sources of
    /// `rate` frames per second; frames outside the source are silent.
    fn brute(e: &Edit, rate: u32, src: &[f32], n: usize) -> Vec<f64> {
        (0..n)
            .map(|i| {
                let t = i as f64 / rate as f64;
                e.voices_in(t, t)
                    .into_iter()
                    .map(|v| {
                        let f = i as i64 + (e.voice_offset(v) * rate as f64).round() as i64;
                        let x = if f >= 0 { src.get(f as usize).copied().unwrap_or(0.0) } else { 0.0 };
                        e.voice_gain(v, t) * x as f64
                    })
                    .sum()
            })
            .collect()
    }

    fn assert_matches_brute(e: &Edit, rate: u32, src: &[f32], n: usize) {
        let out = run(e, rate, src);
        assert!(out.len() >= n, "{} < {n}", out.len());
        let want = brute(e, rate, src, n);
        for i in 0..n {
            assert!((out[i] as f64 - want[i]).abs() <= 1e-4 * want[i].abs().max(1.0), "frame {i}: {} vs {}", out[i], want[i]);
        }
    }

    #[test]
    fn repeat_copies_the_audio_before_the_gap_crossfaded_at_both_ends() {
        // Cut at 100 ms; B starts 40 ms later (offset -40 ms); 10 ms crossfades. The last 60 ms before the cut
        // (40 .. 100 ms of the source) are copied to 90 .. 150 ms (the copy is read with offset -50 ms).
        let e = filled(&[0.100], &[0.0, -0.040], repeat(0.010));
        let j = e.joins()[0];
        assert_eq!(j.kind, JoinKind::Gap);
        assert_eq!(j.mode, GapMode::Repeat);
        assert!(!j.has_fill && j.fill_range().is_none());
        assert!((j.repeat.unwrap().offset(0) + 0.050).abs() < 1e-12);
        let r = j.repeat_range().unwrap();
        assert!((r.0 - 0.090).abs() < 1e-12 && (r.1 - 0.150).abs() < 1e-12, "{r:?}");
        assert!((j.a_fade.0 - 0.090).abs() < 1e-12 && j.a_fade.1 == 0.100);
        assert!(j.b_fade.0 == j.s && (j.b_fade.1 - 0.150).abs() < 1e-12);
        let out = run(&e, RATE, &ramp(300));
        assert_eq!(out.len(), 340, "the length does not change");
        let half_pi = std::f64::consts::FRAC_PI_2;
        for i in 0..90 {
            assert_eq!(out[i], i as f32 + 1.0, "A at {i}");
        }
        for i in 90..100 {
            let x = (i as f64 - 90.0) / 10.0 * half_pi;
            near(out[i], (i as f64 + 1.0) * x.cos() + (i as f64 - 49.0) * x.sin(), "crossfade into the copy");
        }
        for i in 100..140 {
            assert_eq!(out[i], i as f32 - 49.0, "copy at {i}");
        }
        for i in 140..150 {
            let x = (i as f64 - 140.0) / 10.0 * half_pi;
            near(out[i], (i as f64 - 49.0) * x.cos() + (i as f64 - 39.0) * x.sin(), "crossfade out of the copy");
        }
        for i in 150..340 {
            assert_eq!(out[i], i as f32 - 39.0, "B at {i}");
        }
        // The copy is no original fill: the export and the playback do not need the original for it.
        assert_eq!(e.fill_gain(0.120), 0.0);
        assert!(e.fill_ranges().is_empty() && !e.fill_audible(0.0, 1.0));
        // gains() and voice_gain() agree everywhere.
        let mut g = Vec::new();
        for i in 0..2000 {
            let t = i as f64 / 10_000.0;
            e.gains(t, &mut g);
            for v in [Voice::Segment(0), Voice::Segment(1), Voice::Repeat { cut: 0, copy: 0 }] {
                let want = e.voice_gain(v, t) as f32;
                let got = g.iter().find(|x| x.0 == v).map_or(0.0, |x| x.1);
                assert_eq!(got, want, "{v:?} at {t}");
            }
        }
        e.gains(0.120, &mut g);
        assert_eq!(g, vec![(Voice::Repeat { cut: 0, copy: 0 }, 1.0)]);
        assert_eq!(e.voices_in(0.12, 0.12), vec![Voice::Repeat { cut: 0, copy: 0 }]);
        assert_eq!(e.voices_in(0.0, 0.05), vec![Voice::Segment(0)]);
        assert_eq!(e.voices_in(0.2, 0.3), vec![Voice::Segment(1)]);
        assert_eq!(e.voices_in(0.085, 0.095), vec![Voice::Segment(0), Voice::Repeat { cut: 0, copy: 0 }]);
        assert_matches_brute(&e, RATE, &ramp(300), 340);
    }

    #[test]
    fn repeat_with_no_crossfade_has_hard_cuts_and_copies_the_gap() {
        let e = filled(&[0.100], &[0.0, -0.040], repeat(0.0));
        let j = e.joins()[0];
        assert_eq!((j.a_fade, j.b_fade), ((0.1, 0.1), (0.14, 0.14)));
        assert!((j.repeat.unwrap().offset(0) + 0.040).abs() < 1e-12);
        let out = run(&e, RATE, &ramp(300));
        for i in 0..100 {
            assert_eq!(out[i], i as f32 + 1.0, "A at {i}");
        }
        // The last 40 ms before the cut (frames 60..100 of the source, values 61..100).
        assert_eq!(out[100], 61.0);
        assert_eq!(out[139], 100.0);
        for i in 100..140 {
            assert_eq!(out[i], i as f32 - 39.0, "copy at {i}");
        }
        for i in 140..340 {
            assert_eq!(out[i], i as f32 - 39.0, "B at {i}");
        }
    }

    #[test]
    fn repeat_crossfades_are_limited_by_their_segments_and_to_two_seconds() {
        // A is 6 ms long (a = 3 ms), B 94 ms (b = 47 ms): the two sides differ.
        let e = filled(&[0.006, 0.100], &[0.0, -0.020, -0.020], repeat(1.0));
        let j = e.joins()[0];
        assert!((j.fill_in.1 - j.fill_in.0 - 0.003).abs() < 1e-12, "{:?}", j.fill_in);
        assert!((j.fill_out.1 - j.fill_out.0 - 0.047).abs() < 1e-12, "{:?}", j.fill_out);
        assert!((j.repeat.unwrap().offset(0) - (-0.020 - 0.047)).abs() < 1e-12);
        assert_matches_brute(&e, RATE, &ramp(300), 300);
        // Never more than 2 s, and a negative value is 0.
        let e = filled(&[10.0], &[0.0, -3.0], repeat(5.0));
        let j = e.joins()[0];
        assert!((j.fill_in.1 - j.fill_in.0 - 2.0).abs() < 1e-12 && (j.fill_out.1 - j.fill_out.0 - 2.0).abs() < 1e-12);
        let e = filled(&[10.0], &[0.0, -3.0], repeat(-1.0));
        assert_eq!(e.joins()[0].fill_in.1 - e.joins()[0].fill_in.0, 0.0);
    }

    #[test]
    fn repeat_copy_before_the_start_of_the_track_is_silent() {
        // A is 20 ms long, the gap 100 ms: the copy would start 100 ms before the track.
        let e = filled(&[0.020], &[0.0, -0.100], repeat(0.010));
        let out = run(&e, RATE, &ramp(200));
        for i in 30..110 {
            assert_eq!(out[i], 0.0, "silence at {i}");
        }
        // Frame 115 of the output is the copy at source frame 5 (offset -110 ms).
        assert_eq!(out[115], 6.0);
        assert_matches_brute(&e, RATE, &ramp(200), 300);
    }

    #[test]
    fn repeat_copies_near_several_cuts() {
        let e = filled(&[0.050, 0.060, 0.070], &[0.0, -0.010, -0.020, -0.030], repeat(0.010));
        assert_matches_brute(&e, RATE, &ramp(200), 230);
        let mut g = Vec::new();
        for i in 0..2500 {
            let t = i as f64 / 10_000.0;
            e.gains(t, &mut g);
            for v in e.voices_in(t, t) {
                let want = e.voice_gain(v, t) as f32;
                let got = g.iter().find(|x| x.0 == v).map_or(0.0, |x| x.1);
                assert_eq!(got, want, "{v:?} at {t}");
            }
        }
    }

    #[test]
    fn render_keeps_the_source_the_copy_needs_over_many_blocks() {
        // A 6 s gap with 2 s crossfades: the copy reads from 0 to 10 s while the output is at 8 .. 20 s.
        let e = filled(&[10.0], &[0.0, -6.0], repeat(2.0));
        let j = e.joins()[0];
        assert!((j.fill_in.0 - 8.0).abs() < 1e-12 && (j.fill_out.1 - 18.0).abs() < 1e-12);
        let rate = 1000;
        let src = ramp(20_000);
        assert_matches_brute(&e, rate, &src, 26_000);
    }

    fn repeats(w: f64, n: u32) -> GapFill {
        GapFill { repeats: n, ..repeat(w) }
    }

    /// Number of copies of a repeat gap at `t` (voices of the fill that are heard there).
    fn copies_heard(e: &Edit, t: f64) -> usize {
        e.voices_in(t, t).into_iter().filter(|v| matches!(v, Voice::Repeat { .. }) && e.voice_gain(*v, t) > 0.0).count()
    }

    #[test]
    fn two_repeats_of_a_110_ms_gap_with_10_ms_crossfades() {
        // Cut at 100 ms, gap 100 .. 210 ms, w = 10 ms, N = 2: L = 70 ms, copies at 90 .. 160 and 150 .. 220 ms,
        // both reading the source from 30 to 100 ms (copy 0 with offset -60 ms, copy 1 with -120 ms).
        let e = filled(&[0.100], &[0.0, -0.110], repeats(0.010, 2));
        let j = e.joins()[0];
        let r = j.repeat.unwrap();
        assert_eq!(r.count, 2);
        assert!((r.len - 0.070).abs() < 1e-12 && (r.step - 0.060).abs() < 1e-12, "{r:?}");
        assert!((r.copy_range(0).0 - 0.090).abs() < 1e-12 && (r.copy_range(0).1 - 0.160).abs() < 1e-12);
        assert!((r.copy_range(1).0 - 0.150).abs() < 1e-12 && (r.copy_range(1).1 - 0.220).abs() < 1e-12);
        assert!((r.offset(0) + 0.060).abs() < 1e-12 && (r.offset(1) + 0.120).abs() < 1e-12);
        assert_eq!(j.repeat_range().map(|x| ((x.0 * 1e6).round(), (x.1 * 1e6).round())), Some((90_000.0, 220_000.0)));
        let out = run(&e, RATE, &ramp(500));
        assert_eq!(out.len(), 610, "the length does not change");
        assert_eq!(out.len(), run(&filled(&[0.100], &[0.0, -0.110], repeat(0.010)), RATE, &ramp(500)).len());
        let half_pi = std::f64::consts::FRAC_PI_2;
        let x = |i: usize, from: usize| (i as f64 - from as f64) / 10.0 * half_pi;
        for i in 0..90 {
            assert_eq!(out[i], i as f32 + 1.0, "A at {i}");
        }
        // A fades out while copy 0 (source frame i - 60) fades in.
        for i in 90..100 {
            near(out[i], (i as f64 + 1.0) * x(i, 90).cos() + (i as f64 - 59.0) * x(i, 90).sin(), "crossfade into the first copy");
        }
        // Copy 0 alone: source frames 40 ..
        for i in 100..150 {
            assert_eq!(out[i], i as f32 - 59.0, "copy 0 at {i}");
        }
        // The crossfade in the middle of the gap (150 .. 160 ms): copy 0 falls, copy 1 (source frame i - 120) rises.
        for i in 150..160 {
            near(out[i], (i as f64 - 59.0) * x(i, 150).cos() + (i as f64 - 119.0) * x(i, 150).sin(), "middle crossfade");
        }
        for i in 160..210 {
            assert_eq!(out[i], i as f32 - 119.0, "copy 1 at {i}");
        }
        // Copy 1 falls while B (source frame i - 110) rises.
        for i in 210..220 {
            near(out[i], (i as f64 - 119.0) * x(i, 210).cos() + (i as f64 - 109.0) * x(i, 210).sin(), "crossfade out of the last copy");
        }
        for i in 220..610 {
            assert_eq!(out[i], i as f32 - 109.0, "B at {i}");
        }
        assert_matches_brute(&e, RATE, &ramp(500), 610);
    }

    #[test]
    fn three_repeats() {
        // L = (10 + 110 + 10 + 2 * 10) / 3 = 50 ms; copies 90 .. 140, 130 .. 180, 170 .. 220 ms, source from 50 ms.
        let e = filled(&[0.100], &[0.0, -0.110], repeats(0.010, 3));
        let r = e.joins()[0].repeat.unwrap();
        assert_eq!(r.count, 3);
        assert!((r.len - 0.050).abs() < 1e-12 && (r.step - 0.040).abs() < 1e-12);
        for (i, off) in [-0.040, -0.080, -0.120].into_iter().enumerate() {
            assert!((r.offset(i) - off).abs() < 1e-12, "{i}");
        }
        let out = run(&e, RATE, &ramp(500));
        assert_eq!(out.len(), 610);
        // Outside the crossfades one copy plays alone, always the same audio (source frames 50 .. 100).
        for i in 100..130 {
            assert_eq!(out[i], i as f32 - 39.0, "copy 0 at {i}");
        }
        for i in 140..170 {
            assert_eq!(out[i], i as f32 - 79.0, "copy 1 at {i}");
        }
        for i in 180..210 {
            assert_eq!(out[i], i as f32 - 119.0, "copy 2 at {i}");
        }
        // The crossfades between the copies, at 130 .. 140 and 170 .. 180 ms.
        let half_pi = std::f64::consts::FRAC_PI_2;
        for i in 130..140 {
            let x = (i as f64 - 130.0) / 10.0 * half_pi;
            near(out[i], (i as f64 - 39.0) * x.cos() + (i as f64 - 79.0) * x.sin(), "first crossfade");
        }
        for i in 170..180 {
            let x = (i as f64 - 170.0) / 10.0 * half_pi;
            near(out[i], (i as f64 - 79.0) * x.cos() + (i as f64 - 119.0) * x.sin(), "second crossfade");
        }
        assert_matches_brute(&e, RATE, &ramp(500), 610);
        // gains() and voice_gain() agree everywhere, for every copy.
        let mut g = Vec::new();
        for i in 0..3000 {
            let t = i as f64 / 10_000.0;
            e.gains(t, &mut g);
            let voices = e.voices_in(t, t);
            for v in &voices {
                let want = e.voice_gain(*v, t) as f32;
                let got = g.iter().find(|x| x.0 == *v).map_or(0.0, |x| x.1);
                assert_eq!(got, want, "{v:?} at {t}");
            }
            for (v, gain) in &g {
                assert!(voices.contains(v) && *gain > 0.0, "{v:?} at {t}");
            }
        }
        // Equal power in the crossfade between the copies.
        e.gains(0.135, &mut g);
        let sum: f32 = g.iter().map(|x| x.1 * x.1).sum();
        assert!((sum - 1.0).abs() < 1e-5, "{sum}");
    }

    #[test]
    fn one_repeat_is_what_it_was() {
        let a = filled(&[0.100], &[0.0, -0.040], repeats(0.010, 1));
        let b = filled(&[0.100], &[0.0, -0.040], repeat(0.010));
        assert_eq!(a, b);
        let r = a.joins()[0].repeat.unwrap();
        assert_eq!(r.count, 1);
        // The last 60 ms before the cut, over 90 .. 150 ms, crossfaded over 10 ms at both ends.
        assert!((r.len - 0.060).abs() < 1e-12 && (r.offset(0) + 0.050).abs() < 1e-12);
        assert_eq!(a.voices_in(0.12, 0.12), vec![Voice::Repeat { cut: 0, copy: 0 }]);
    }

    #[test]
    fn repeat_limit_formula() {
        // G = 110 ms, w = 10 ms: G / w + 1 = 12.
        assert_eq!(repeat_limit(0.130, 0.010), 12);
        let e = filled(&[0.100], &[0.0, -0.110], repeats(0.010, 50));
        assert_eq!(e.max_repeats(0, &e.gaps[0]), 12);
        // Asking for more uses the limit, without changing what is stored.
        assert_eq!(e.joins()[0].repeat.unwrap().count, 12);
        assert_eq!(e.gaps[0].repeats, 50);
        // At the limit the copies are exactly 2 w long and no more than two of them are heard at once.
        let r = e.joins()[0].repeat.unwrap();
        assert!((r.len - 0.020).abs() < 1e-12, "{}", r.len);
        for i in 0..3000 {
            let t = 0.080 + i as f64 / 10_000.0;
            let n = copies_heard(&e, t);
            assert!(n <= 2, "{n} copies at {t}");
            let mut g = Vec::new();
            e.gains(t, &mut g);
            assert!(g.iter().filter(|x| matches!(x.0, Voice::Repeat { .. })).count() <= 2, "gains at {t}");
        }
        // One more would make the copies shorter than 2 w.
        let one_more = filled(&[0.100], &[0.0, -0.110], repeats(0.010, 13));
        assert_eq!(one_more.joins()[0].repeat.unwrap().count, 12);
        // At least 1, at most 100.
        assert_eq!(repeat_limit(0.005, 0.010), 1);
        assert_eq!(repeat_limit(0.0, 0.010), 1);
        assert_eq!(repeat_limit(1000.0, 0.010), MAX_REPEATS);
        // A float result a hair below a whole number still counts (0.13 / 0.01 - 1 = 11.999999999999998).
        assert_eq!(repeat_limit(0.12, 0.01), 11);
        assert_eq!(repeat_limit(0.13, 0.01), 12);
        // Not a gap: no limit but the maximum.
        let overlap = filled(&[0.100], &[0.0, 0.050], repeats(0.010, 3));
        assert_eq!(overlap.max_repeats(0, &overlap.gaps[0]), MAX_REPEATS);
        let seamless = filled(&[0.100], &[0.0, 0.0], repeats(0.010, 3));
        assert_eq!(seamless.max_repeats(0, &seamless.gaps[0]), MAX_REPEATS);
    }

    #[test]
    fn repeat_limit_with_short_segments() {
        // A is 6 ms long (a = 3 ms), B is long (b = 10 ms), gap 40 ms: (3 + 40 + 10) / 10 - 1 = 4.3.
        let e = filled(&[0.006, 0.500], &[0.0, -0.040, -0.040], repeats(0.010, 100));
        let j = e.joins()[0];
        assert_eq!(e.max_repeats(0, &e.gaps[0]), 4);
        let r = j.repeat.unwrap();
        assert_eq!(r.count, 4);
        assert!((r.rise - 0.003).abs() < 1e-12 && (r.fall - 0.010).abs() < 1e-12);
        // L = (53 + 3 * 10) / 4 = 20.75 ms >= 2 w; the copies cover the range of the single copy.
        assert!((r.len - 0.02075).abs() < 1e-12, "{}", r.len);
        assert!((r.copy_range(0).0 - j.fill_in.0).abs() < 1e-12 && (r.copy_range(3).1 - j.fill_out.1).abs() < 1e-12);
        assert_matches_brute(&e, RATE, &ramp(800), 600);
        // A is 1 ms long (a = 0.5 ms): (0.5 + 40 + 10) / 10 - 1 = 4.05.
        let e = filled(&[0.001, 0.500], &[0.0, -0.040, -0.040], repeats(0.010, 100));
        assert_eq!(e.max_repeats(0, &e.gaps[0]), 4);
        // A gap shorter than the crossfade, or a crossfade as long as the whole gap: one.
        let e = filled(&[0.100], &[0.0, -0.005], repeats(0.010, 5));
        assert_eq!(e.max_repeats(0, &e.gaps[0]), 1);
        let e = filled(&[0.100], &[0.0, -0.005], repeats(2.0, 5));
        assert_eq!(e.max_repeats(0, &e.gaps[0]), 1);
        assert_eq!(e.joins()[0].repeat.unwrap().count, 1);
    }

    #[test]
    fn repeats_without_a_crossfade_are_hard_cuts() {
        // Gap 100 .. 140 ms, no crossfade, 4 repeats: L = 10 ms; every copy plays source frames 90 .. 100.
        let e = filled(&[0.100], &[0.0, -0.040], repeats(0.0, 4));
        assert_eq!(e.max_repeats(0, &e.gaps[0]), MAX_REPEATS);
        let r = e.joins()[0].repeat.unwrap();
        assert_eq!(r.count, 4);
        assert!((r.len - 0.010).abs() < 1e-12 && (r.step - 0.010).abs() < 1e-12);
        let out = run(&e, RATE, &ramp(300));
        assert_eq!(out.len(), 340);
        for i in 0..100 {
            assert_eq!(out[i], i as f32 + 1.0);
        }
        // Each frame belongs to the last copy that has started by then (the boundaries are floats, a frame at one
        // of them goes to the copy the float rule says, never to none or two).
        for i in 100..140 {
            let c = (0..r.count).rev().find(|&c| r.copy_start(c) <= i as f64 / 1000.0).unwrap();
            let from = i as i64 + (r.offset(c) * 1000.0).round() as i64;
            assert_eq!(out[i], from as f32 + 1.0, "{i}");
        }
        for i in 140..340 {
            assert_eq!(out[i], i as f32 - 39.0, "B at {i}");
        }
        // Exactly one voice with gain 1 at every frame.
        for i in 0..340 {
            let t = i as f64 / 1000.0;
            let heard: Vec<f64> = e.voices_in(t, t).into_iter().map(|v| e.voice_gain(v, t)).filter(|g| *g > 0.0).collect();
            assert_eq!(heard, vec![1.0], "frame {i}");
        }
        assert_matches_brute(&e, RATE, &ramp(300), 340);
        // The most there is.
        let many = filled(&[0.100], &[0.0, -0.400], repeats(0.0, 500));
        assert_eq!(many.joins()[0].repeat.unwrap().count, 100);
    }

    #[test]
    fn hard_cut_copies_meet_exactly_for_awkward_gaps_and_rates() {
        for rate in [44_100u32, 48_000] {
            for g in [0.1, 0.11, 1.0 / 3.0, 0.0370370, 0.7, 1.234567] {
                for n in 2..=100u32 {
                    let e = filled(&[2.0], &[0.0, -g], repeats(0.0, n));
                    let r = e.joins()[0].repeat.unwrap();
                    assert_eq!(r.count, n as usize);
                    // The ends meet bit for bit, and the first and last ones meet the segments.
                    for i in 0..r.count - 1 {
                        assert_eq!(r.copy_range(i).1, r.copy_range(i + 1).0);
                    }
                    let j = e.joins()[0];
                    assert_eq!((r.copy_range(0).0, r.copy_range(r.count - 1).1), (j.e, j.s));
                    // Every frame around every boundary has exactly one voice with gain > 0.
                    let mut bounds = vec![j.e, j.s];
                    bounds.extend((0..r.count).map(|i| r.copy_range(i).0));
                    for b in bounds {
                        let k = (b * rate as f64).round() as i64;
                        for f in k - 3..=k + 3 {
                            let t = f as f64 / rate as f64;
                            let audible = e.voices_in(t, t).into_iter().filter(|v| e.voice_gain(*v, t) > 0.0).count();
                            assert_eq!(audible, 1, "gap {g}, {n} repeats, rate {rate}, frame {f}");
                            let mut gains = Vec::new();
                            e.gains(t, &mut gains);
                            assert_eq!(gains.len(), 1, "gains(): gap {g}, {n} repeats, rate {rate}, frame {f}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn stored_repeats_come_back_when_the_gap_is_long_enough_again() {
        let mut e = filled(&[0.100], &[0.0, -0.110], repeats(0.010, 12));
        assert_eq!(e.joins()[0].repeat.unwrap().count, 12);
        // Move the right segment 50 ms to the left: the gap is 60 ms, at most 7.
        e.offsets[1] = -0.060;
        assert_eq!(e.joins()[0].repeat.unwrap().count, 7);
        assert_eq!(e.gaps[0].repeats, 12);
        // The gap is gone (overlap), then long again.
        e.offsets[1] = 0.050;
        assert!(e.joins()[0].repeat.is_none());
        assert_eq!(e.gaps[0].repeats, 12);
        e.offsets[1] = -0.110;
        assert_eq!(e.joins()[0].repeat.unwrap().count, 12);
    }

    #[test]
    fn copies_by_index_arithmetic_match_a_scan() {
        let e = filled(&[0.100], &[0.0, -0.400], repeats(0.010, 30));
        let r = e.joins()[0].repeat.unwrap();
        assert_eq!(r.count, 30);
        for i in 0..1200 {
            let (t0, t1) = (i as f64 / 1000.0 - 0.1, i as f64 / 1000.0 - 0.1 + (i % 7) as f64 / 1000.0);
            let want: Vec<usize> = (0..r.count).filter(|&c| r.copy_range(c).0 <= t1 && r.copy_range(c).1 >= t0).collect();
            assert_eq!(r.copies_in(t0, t1).collect::<Vec<_>>(), want, "{t0} {t1}");
        }
        assert_eq!(r.copies_in(f64::NEG_INFINITY, f64::INFINITY).count(), 30);
        assert_eq!(r.copies_in(10.0, 11.0).count(), 0);
        assert_eq!(r.copies_in(-11.0, -10.0).count(), 0);
    }

    #[test]
    fn render_keeps_the_source_every_copy_needs_over_many_blocks() {
        // A 6 s gap with 2 s crossfades, 3 repeats: L = (10 + 2 * 2) / 3 s; every copy starts reading at 10 - L again
        // while the output is at 8 .. 18 s.
        let e = filled(&[10.0], &[0.0, -6.0], repeats(2.0, 3));
        let r = e.joins()[0].repeat.unwrap();
        assert_eq!(r.count, 3);
        assert!((r.len - 14.0 / 3.0).abs() < 1e-12);
        assert_matches_brute(&e, 1000, &ramp(20_000), 26_000);
        // The limit here is 4 and used.
        let e = filled(&[10.0], &[0.0, -6.0], repeats(2.0, 9));
        assert_eq!(e.joins()[0].repeat.unwrap().count, 4);
        assert_matches_brute(&e, 1000, &ramp(20_000), 26_000);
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
        assert_eq!(g, vec![(Voice::Segment(0), 1.0)]);
        e.gains(0.075, &mut g);
        assert_eq!(g, vec![(Voice::Segment(1), 1.0)]);
        // Gap 0.100 .. 0.110 (cut 0.100): silent in the middle, fading at the edges.
        e.gains(0.105, &mut g);
        assert!(g.is_empty(), "{g:?}");
        e.gains(0.098, &mut g);
        assert_eq!(g.len(), 1);
        assert!(g[0].0 == Voice::Segment(1) && g[0].1 < 1.0 && g[0].1 > 0.0);
        // Overlap 0.140 .. 0.150.
        e.gains(0.145, &mut g);
        assert_eq!(g.iter().map(|x| x.0).collect::<Vec<_>>(), vec![Voice::Segment(2), Voice::Segment(3)]);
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

    // ---------------------------------------------------------------- deleted segments

    /// The invariants of the model.
    fn valid(e: &Edit) {
        assert_eq!(e.resume.len(), e.cuts.len());
        assert_eq!(e.gaps.len(), e.cuts.len());
        assert_eq!(e.offsets.len(), e.cuts.len() + 1);
        for j in 0..e.cuts.len() {
            assert!(e.cuts[j] <= e.resume[j], "resume {j}: {e:?}");
            if j + 1 < e.cuts.len() {
                assert!(e.resume[j] < e.cuts[j + 1], "next cut {j}: {e:?}");
            }
        }
        assert!(e.head.zip(e.end_u(0)).is_none_or(|(h, c)| h < c), "head: {e:?}");
        assert!(e.tail.zip(e.start_u(e.len() - 1)).is_none_or(|(t, s)| s < t), "tail: {e:?}");
    }

    /// gains() lists exactly the voices voice_gain() says are heard, with the same gains.
    fn assert_gains_agree(e: &Edit, t_max: f64) {
        let mut g = Vec::new();
        let n = (t_max / 0.0003) as usize;
        for i in 0..n {
            let t = i as f64 * 0.0003;
            e.gains(t, &mut g);
            let voices = e.voices_in(t, t);
            for v in &voices {
                let want = e.voice_gain(*v, t) as f32;
                let got = g.iter().find(|x| x.0 == *v).map_or(0.0, |x| x.1);
                assert_eq!(got, want, "{v:?} at {t}");
            }
            for (v, gain) in &g {
                assert!(voices.contains(v) && *gain > 0.0, "{v:?} at {t}");
            }
        }
    }

    fn fade_x(t: f64, from: f64, len: f64) -> f64 {
        (t - from) / len * std::f64::consts::FRAC_PI_2
    }

    #[test]
    fn deleting_a_middle_segment_leaves_a_gap() {
        let mut e = edit(&[0.1, 0.2], &[0.0, 0.0, 0.0]);
        let len = e.delete_segment(1, false, f64::INFINITY).unwrap();
        assert!((len - 0.1).abs() < 1e-12);
        valid(&e);
        assert_eq!((e.cuts.clone(), e.resume.clone(), e.offsets.clone()), (vec![0.1], vec![0.2], vec![0.0, 0.0]));
        assert_eq!((e.head, e.tail, e.gaps.len()), (None, None, 1));
        let j = e.join(0);
        assert_eq!(j.kind, JoinKind::Gap);
        assert_eq!((j.e, j.s), (0.1, 0.2));
        // The segments do not move; the audio of the deleted one is not played.
        let out = run(&e, RATE, &ramp(400));
        assert_eq!(out.len(), 400);
        for i in 0..90 {
            assert_eq!(out[i], i as f32 + 1.0, "A at {i}");
        }
        for i in 90..100 {
            near(out[i], (i as f64 + 1.0) * fade_x(i as f64 / 1000.0, 0.09, 0.01).cos(), "fade out");
        }
        for i in 100..=200 {
            assert_eq!(out[i], 0.0, "silence at {i}");
        }
        for i in 200..210 {
            near(out[i], (i as f64 + 1.0) * fade_x(i as f64 / 1000.0, 0.2, 0.01).sin(), "fade in");
        }
        for i in 210..400 {
            assert_eq!(out[i], i as f32 + 1.0, "B at {i}");
        }
        assert_matches_brute(&e, RATE, &ramp(400), 400);
        assert_gains_agree(&e, 0.45);
    }

    #[test]
    fn deleting_a_middle_segment_with_shift_closes_the_gap() {
        let mut e = edit(&[0.1, 0.2], &[0.0, 0.0, 0.0]);
        let len = e.delete_segment(1, true, f64::INFINITY).unwrap();
        assert!((len - 0.1).abs() < 1e-12);
        valid(&e);
        assert_eq!((e.cuts.clone(), e.resume.clone(), e.offsets.clone()), (vec![0.1], vec![0.2], vec![0.0, 0.1]));
        let j = e.join(0);
        assert_eq!(j.kind, JoinKind::Joined);
        assert_eq!((j.e, j.s), (0.1, 0.1));
        // A plain hard cut: no fade range.
        assert_eq!(j.a_fade, (0.1, 0.1));
        assert_eq!(j.b_fade, (0.1, 0.1));
        assert!(!j.has_fill && j.repeat.is_none());
        let out = run(&e, RATE, &ramp(400));
        assert_eq!(out.len(), 300, "shorter by the deleted segment");
        for i in 0..=97 {
            assert_eq!(out[i], i as f32 + 1.0, "before at {i}");
        }
        for i in 98..300 {
            let want = if i < 100 { i as f32 + 1.0 } else { i as f32 + 101.0 };
            assert_eq!(out[i], want, "exactly one piece at {i}");
        }
        assert_matches_brute(&e, RATE, &ramp(400), 300);
        assert_gains_agree(&e, 0.35);
        // The same with a short neighbour (A is 3 ms long): still a hard cut.
        let mut e = edit(&[0.003, 0.1, 0.2], &[0.0, 0.0, 0.0, 0.0]);
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        let j = e.join(0);
        assert_eq!(j.kind, JoinKind::Joined);
        assert_eq!(j.a_fade, (j.e, j.e));
        assert_eq!(j.b_fade, (j.e, j.e));
        let out = run(&e, RATE, &ramp(400));
        for (i, v) in out.iter().enumerate() {
            let want = if i < 3 { i as f32 + 1.0 } else { i as f32 + 98.0 };
            assert_eq!(*v, want, "short neighbour at {i}");
        }
        assert_gains_agree(&e, 0.35);
        // The cut falls between two samples: every sample is one piece's, split at the cut.
        let mut e = edit(&[0.1005, 0.2005], &[0.0, 0.0, 0.0]);
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        assert_eq!(e.join(0).kind, JoinKind::Joined);
        let out = run(&e, RATE, &ramp(400));
        assert!(out.len() >= 299);
        for (i, v) in out.iter().enumerate() {
            let want = if i <= 100 { i as f32 + 1.0 } else { i as f32 + 101.0 };
            assert_eq!(*v, want, "between samples at {i}");
        }
    }

    #[test]
    fn deleting_the_first_segment() {
        let mut e = edit(&[0.1, 0.2], &[0.0, 0.0, 0.0]);
        let len = e.delete_segment(0, false, f64::INFINITY).unwrap();
        assert!((len - 0.1).abs() < 1e-12, "{len}");
        valid(&e);
        assert_eq!((e.head, e.tail), (Some(0.1), None));
        assert_eq!((e.cuts.clone(), e.resume.clone(), e.offsets.clone()), (vec![0.2], vec![0.2], vec![0.0, 0.0]));
        assert_eq!(e.span(0), (0.1, 0.2));
        assert_eq!(e.joins()[0].kind, JoinKind::Seamless);
        // Silence where it was, a 5 ms fade in at the head, the rest in place.
        let out = run(&e, RATE, &ramp(400));
        assert_eq!(out.len(), 400);
        for i in 0..=100 {
            assert_eq!(out[i], 0.0, "silence at {i}");
        }
        for i in 100..105 {
            near(out[i], (i as f64 + 1.0) * fade_x(i as f64 / 1000.0, 0.1, 0.005).sin(), "fade in");
        }
        for i in 105..400 {
            assert_eq!(out[i], i as f32 + 1.0, "at {i}");
        }
        assert_matches_brute(&e, RATE, &ramp(400), 400);
        assert_gains_agree(&e, 0.45);
        assert!(e.outside(0.05) && !e.outside(0.15));
        // With shift: later segments move earlier by 100 ms; the first now starts at 0.
        let mut e = edit(&[0.1, 0.2], &[0.0, 0.0, 0.0]);
        e.delete_segment(0, true, f64::INFINITY).unwrap();
        valid(&e);
        assert_eq!((e.head, e.offsets.clone()), (Some(0.1), vec![0.1, 0.1]));
        let out = run(&e, RATE, &ramp(400));
        assert_eq!(out.len(), 300);
        assert_eq!(out[0], 0.0);
        for i in 0..5 {
            near(out[i], (i as f64 + 101.0) * fade_x(i as f64 / 1000.0, 0.0, 0.005).sin(), "fade in");
        }
        for i in 5..300 {
            assert_eq!(out[i], i as f32 + 101.0, "at {i}");
        }
        assert_matches_brute(&e, RATE, &ramp(400), 300);
    }

    #[test]
    fn deleting_the_first_segment_counts_from_the_start_of_the_track() {
        // The first segment starts at 0 even with a negative head; a head counts from there.
        let mut e = edit(&[0.1, 0.2], &[0.0, 0.0, 0.0]);
        e.head = Some(-0.5);
        let len = e.delete_segment(0, true, f64::INFINITY).unwrap();
        assert!((len - 0.1).abs() < 1e-12, "{len}");
        let mut e = edit(&[0.1, 0.2, 0.3], &[0.0; 4]);
        e.delete_segment(0, false, f64::INFINITY).unwrap();
        // Now the first segment starts at 0.1 (the head).
        let len = e.delete_segment(0, true, f64::INFINITY).unwrap();
        assert!((len - 0.1).abs() < 1e-12, "{len}");
        assert_eq!(e.head, Some(0.2));
        valid(&e);
    }

    #[test]
    fn deleting_the_last_segment() {
        for ripple in [false, true] {
            let mut e = edit(&[0.1, 0.2], &[0.0, 0.0, 0.0]);
            let len = e.delete_segment(2, ripple, 0.4).unwrap();
            assert!((len - 0.2).abs() < 1e-12, "{len}");
            valid(&e);
            assert_eq!((e.head, e.tail), (None, Some(0.2)));
            assert_eq!((e.cuts.clone(), e.resume.clone(), e.offsets.clone()), (vec![0.1], vec![0.1], vec![0.0, 0.0]));
            // Shift makes no difference: nothing is after it.
            let out = run(&e, RATE, &ramp(400));
            assert_eq!(out.len(), 200, "the output ends at the tail");
            for i in 0..=195 {
                assert_eq!(out[i], i as f32 + 1.0, "at {i}");
            }
            for i in 195..200 {
                near(out[i], (i as f64 + 1.0) * fade_x(i as f64 / 1000.0, 0.195, 0.005).cos(), "fade out");
            }
            assert_matches_brute(&e, RATE, &ramp(400), 200);
            assert_gains_agree(&e, 0.25);
            assert!(e.outside(0.2) && !e.outside(0.199));
        }
        // Without a known end the length is not known.
        let mut e = edit(&[0.1], &[0.0, 0.0]);
        assert!(e.delete_segment(1, false, f64::INFINITY).unwrap().is_infinite());
        // The tail only matters when it is before the end of the source.
        assert_eq!(run(&e, RATE, &ramp(50)).len(), 50);
        // With an offset the output ends at tail - offset.
        let mut e = edit(&[0.1, 0.2], &[0.0, 0.0, 0.05]);
        e.delete_segment(2, true, 1.0).unwrap();
        e.offsets[1] = 0.05;
        assert_eq!(run(&e, RATE, &ramp(400)).len(), 150);
    }

    #[test]
    fn the_only_segment_cannot_be_deleted() {
        let mut e = Edit::new(0.3);
        assert_eq!(e.delete_segment(0, false, 1.0), Err("The only segment cannot be deleted."));
        assert_eq!(e, Edit::new(0.3));
        let mut e = edit(&[0.1], &[0.0, 0.0]);
        e.delete_segment(0, false, 1.0).unwrap();
        assert_eq!(e.delete_segment(0, true, 1.0), Err("The only segment cannot be deleted."));
        assert_eq!(e.head, Some(0.1));
    }

    #[test]
    fn deleting_next_to_existing_gaps_and_overlaps() {
        // Gap of 50 ms before segment 1, which is 100 ms long and followed by a seamless join.
        let base = edit(&[0.1, 0.2], &[0.0, -0.05, -0.05]);
        assert_eq!(base.join(0).kind, JoinKind::Gap);
        let gap = |e: &Edit| e.join(0).s - e.join(0).e;
        let mut e = base.clone();
        e.delete_segment(1, false, f64::INFINITY).unwrap();
        valid(&e);
        assert!((gap(&e) - 0.15).abs() < 1e-12, "the old gap and the deleted segment: {}", gap(&e));
        let mut e = base.clone();
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        valid(&e);
        assert!((gap(&e) - 0.05).abs() < 1e-12, "the old gap stays: {}", gap(&e));
        assert_eq!(e.offsets, vec![0.0, 0.05]);
        // Overlap of 30 ms: segment 1 starts 30 ms before the end of segment 0.
        let base = edit(&[0.1, 0.2], &[0.0, 0.03, 0.03]);
        assert_eq!(base.join(0).kind, JoinKind::Overlap);
        let mut e = base.clone();
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        valid(&e);
        let j = e.join(0);
        assert_eq!(j.kind, JoinKind::Overlap);
        assert!((j.e - j.s - 0.03).abs() < 1e-12, "{j:?}");
        let mut e = base.clone();
        e.delete_segment(1, false, f64::INFINITY).unwrap();
        let j = e.join(0);
        assert_eq!(j.kind, JoinKind::Gap);
        assert!((j.s - j.e - 0.07).abs() < 1e-12, "{j:?}");
        assert_matches_brute(&e, RATE, &ramp(400), 370);
        // Deleting next to a gap on the other side too: both gaps add up.
        let base = edit(&[0.1, 0.2], &[0.0, -0.02, -0.07]);
        let mut e = base.clone();
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        assert!((gap(&e) - 0.07).abs() < 1e-12, "{}", gap(&e));
        // The fill settings are those of the left join.
        let mut base = edit(&[0.1, 0.2], &[0.0, -0.02, -0.07]);
        base.gaps[0] = GapFill { mode: GapMode::Original, ..GapFill::default() };
        base.gaps[1] = GapFill { mode: GapMode::Repeat, ..GapFill::default() };
        base.delete_segment(1, true, f64::INFINITY).unwrap();
        assert_eq!(base.gaps, vec![GapFill { mode: GapMode::Original, ..GapFill::default() }]);
    }

    #[test]
    fn seamless_joins_are_unaffected_by_a_deletion_elsewhere() {
        let mut e = edit(&[0.1, 0.2, 0.3], &[0.0; 4]);
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        valid(&e);
        assert_eq!(e.joins().iter().map(|j| j.kind).collect::<Vec<_>>(), vec![JoinKind::Joined, JoinKind::Seamless]);
        let out = run(&e, RATE, &ramp(400));
        assert_eq!(out.len(), 300);
        for i in 103..300 {
            assert_eq!(out[i], i as f32 + 101.0, "at {i}");
        }
        // Without any deletion nothing changed: still exact copies.
        let e = edit(&[0.030, 0.060], &[0.005, 0.005, 0.005]);
        assert!(!e.has_removed());
        assert_eq!(run(&e, RATE, &ramp(100)), ramp(100)[5..]);
    }

    #[test]
    fn a_repeat_after_a_deletion_copies_the_audio_before_the_removed_part() {
        let mut e = filled(&[0.3, 0.4], &[0.0, 0.0, 0.0], repeat(0.010));
        e.delete_segment(1, false, f64::INFINITY).unwrap();
        let j = e.join(0);
        assert_eq!((j.kind, j.mode), (JoinKind::Gap, GapMode::Repeat));
        let r = j.repeat.unwrap();
        // 10 + 100 + 10 ms: the last 120 ms before the cut at 0.3 (not before the resume point at 0.4).
        assert!((r.len - 0.12).abs() < 1e-12 && (r.src - 0.18).abs() < 1e-12, "{r:?}");
        assert!((r.start - 0.29).abs() < 1e-12 && (r.end - 0.41).abs() < 1e-12);
        let out = run(&e, RATE, &ramp(600));
        assert_eq!(out.len(), 600);
        // Output frame 310 plays source frame 200 (offset -110 ms).
        assert_eq!(out[310], 201.0);
        assert_eq!(out[399], 290.0);
        for i in 0..290 {
            assert_eq!(out[i], i as f32 + 1.0);
        }
        for i in 411..600 {
            assert_eq!(out[i], i as f32 + 1.0);
        }
        assert_matches_brute(&e, RATE, &ramp(600), 600);
        assert_gains_agree(&e, 0.7);
        // With shift it is a join, there is nothing to repeat.
        let mut e = filled(&[0.3, 0.4], &[0.0, 0.0, 0.0], repeat(0.010));
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        assert!(e.joins()[0].repeat.is_none());
    }

    #[test]
    fn several_deletions_in_a_row() {
        let src = ramp(600);
        let mut e = edit(&[0.1, 0.2, 0.3, 0.4], &[0.0; 5]);
        e.delete_segment(2, true, f64::INFINITY).unwrap();
        valid(&e);
        assert_eq!((e.cuts.clone(), e.resume.clone()), (vec![0.1, 0.2, 0.4], vec![0.1, 0.3, 0.4]));
        assert!(e.offsets.iter().zip([0.0, 0.0, 0.1, 0.1]).all(|(a, b)| (a - b).abs() < 1e-12), "{:?}", e.offsets);
        assert_eq!(run(&e, RATE, &src).len(), 500);
        assert_matches_brute(&e, RATE, &src, 500);
        e.delete_segment(1, false, f64::INFINITY).unwrap();
        valid(&e);
        assert_eq!((e.cuts.clone(), e.resume.clone()), (vec![0.1, 0.4], vec![0.3, 0.4]));
        assert!(e.offsets.iter().zip([0.0, 0.1, 0.1]).all(|(a, b)| (a - b).abs() < 1e-12), "{:?}", e.offsets);
        let out = run(&e, RATE, &src);
        assert_eq!(out.len(), 500);
        assert_eq!(out[50], 51.0);
        assert_eq!(out[150], 0.0, "the gap");
        assert_eq!(out[250], 351.0);
        assert_eq!(out[450], 551.0);
        assert_matches_brute(&e, RATE, &src, 500);
        e.delete_segment(0, true, f64::INFINITY).unwrap();
        valid(&e);
        assert_eq!(e.head, Some(0.3));
        let out = run(&e, RATE, &src);
        assert_matches_brute(&e, RATE, &src, out.len());
        assert_gains_agree(&e, 0.5);
        e.delete_segment(1, false, 0.6).unwrap();
        valid(&e);
        assert_eq!((e.head, e.tail, e.len()), (Some(0.3), Some(0.4), 1));
        // 100 ms of audio, with the fade in and out; the rest is silent.
        let out = run(&e, RATE, &src);
        assert_matches_brute(&e, RATE, &src, out.len());
        assert!((e.span(0).0 - 0.1).abs() < 1e-12 && (e.span(0).1 - 0.2).abs() < 1e-12, "{:?}", e.span(0));
        assert_eq!(e.delete_segment(0, false, 0.6), Err("The only segment cannot be deleted."));
    }

    #[test]
    fn removing_a_cut_brings_the_removed_audio_back() {
        let mut e = edit(&[0.1, 0.2], &[0.05, 0.05, 0.05]);
        e.delete_segment(1, false, f64::INFINITY).unwrap();
        assert_eq!(e.join(0).kind, JoinKind::Gap);
        e.remove_cut(0);
        valid(&e);
        assert_eq!(e, Edit::new(0.05));
        assert_eq!(run(&e, RATE, &ramp(300)), ramp(300)[50..]);
        // With three segments: the merged segment keeps the left offset and plays the removed audio.
        let mut e = edit(&[0.1, 0.2, 0.3], &[0.0, 0.0, 0.0, 0.0]);
        e.delete_segment(1, false, f64::INFINITY).unwrap();
        assert_eq!((e.cuts.clone(), e.resume.clone()), (vec![0.1, 0.3], vec![0.2, 0.3]));
        e.remove_cut(0);
        valid(&e);
        assert_eq!((e.cuts.clone(), e.resume.clone(), e.offsets.clone()), (vec![0.3], vec![0.3], vec![0.0, 0.0]));
        assert!(!e.has_removed());
        assert_eq!(run(&e, RATE, &ramp(400)), ramp(400));
        // Head and tail stay.
        let mut e = edit(&[0.1, 0.2], &[0.0; 3]);
        e.delete_segment(0, false, f64::INFINITY).unwrap();
        e.remove_cut(0);
        assert_eq!((e.head, e.len()), (Some(0.1), 1));
        assert!(e.has_removed());
    }

    #[test]
    fn splitting_near_the_edges_of_a_deleted_part() {
        // After deleting the first segment the track starts at the head (0.1).
        let mut e = edit(&[0.1, 0.3], &[0.0; 3]);
        e.delete_segment(0, false, f64::INFINITY).unwrap();
        assert_eq!(e.split(0.105, 0.010, GapFill::default()), Err("Too close to another cut."));
        assert_eq!(e.split(0.05, 0.010, GapFill::default()), Err("Click inside a segment, not before the start or after the end."));
        assert_eq!(e.split(0.15, 0.010, GapFill::default()), Ok(0));
        valid(&e);
        assert_eq!((e.cuts.clone(), e.resume.clone(), e.offsets.clone()), (vec![0.15, 0.3], vec![0.15, 0.3], vec![0.0; 3]));
        // After deleting the last one: the tail.
        let mut e = edit(&[0.1, 0.3], &[0.0; 3]);
        e.delete_segment(2, false, 1.0).unwrap();
        assert_eq!(e.split(0.295, 0.010, GapFill::default()), Err("Too close to another cut."));
        assert_eq!(e.split(0.5, 0.010, GapFill::default()), Err("Click inside a segment, not before the start or after the end."));
        assert_eq!(e.split(0.2, 0.010, GapFill::default()), Ok(1));
        valid(&e);
        // A deleted middle segment: the resume point counts as an edge of the right segment.
        let mut e = edit(&[0.1, 0.3], &[0.0; 3]);
        e.delete_segment(1, false, 1.0).unwrap();
        assert_eq!(e.split(0.305, 0.010, GapFill::default()), Err("Too close to another cut."));
        assert_eq!(e.split(0.35, 0.010, GapFill::default()), Ok(1));
    }

    /// A reader that counts the bytes read.
    struct Counting<'a, R: Read>(R, &'a std::cell::Cell<usize>);

    impl<R: Read> Read for Counting<'_, R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.set(self.1.get() + n);
            Ok(n)
        }
    }

    #[test]
    fn the_output_ends_at_the_tail_over_many_blocks_and_the_whole_source_is_read() {
        // 10 s at 48 kHz; the last segment ends at 3 s (the output is 3 s long), the decoder's pipe is read to its end.
        let rate = 48_000u32;
        let src = ramp(480_000);
        let mut e = edit(&[1.0], &[0.0, 0.5]);
        e.tail = Some(3.5);
        valid(&e);
        let bytes: Vec<u8> = src.iter().flat_map(|s| s.to_le_bytes()).collect();
        let read = std::cell::Cell::new(0);
        let mut out = Vec::new();
        let frames = render(&e, rate, 1, Counting(&bytes[..], &read), None, None, &mut out, &Progress::default()).unwrap();
        assert_eq!(frames, 3 * rate as u64);
        assert_eq!(out.len(), 3 * rate as usize * 4);
        assert_eq!(read.get(), bytes.len(), "the source is read to the end");
        let out: Vec<f32> = out.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        // Far from the tail and the join: segment 0 plays as is, segment 1 reads 0.5 s later.
        assert_eq!(out[1000], 1001.0);
        assert_eq!(out[100_000], 100_000.0 + 24_000.0 + 1.0);
        assert!(*out.last().unwrap() > 0.0);
        assert!(out[3 * rate as usize - 1].abs() < out[3 * rate as usize - 300].abs());
    }

    #[test]
    fn locate_and_active_at_with_head_tail_and_joined() {
        let mut e = edit(&[0.1, 0.2], &[0.0; 3]);
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        // The joined crossfade is no overlap and no gap.
        assert_eq!(e.locate(0.1), Place::Inside(1));
        assert_eq!(e.locate(0.0999), Place::Inside(0));
        assert_eq!(e.active_at(0.05), 0);
        assert_eq!(e.active_at(0.15), 1);
        let mut e = edit(&[0.1, 0.2], &[0.0; 3]);
        e.delete_segment(1, false, f64::INFINITY).unwrap();
        assert_eq!(e.locate(0.15), Place::Gap { before: 0, after: 1 });
        assert_eq!(e.active_at(0.15), 1);
    }
}
