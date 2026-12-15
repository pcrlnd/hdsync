//! Playback rendered in pieces: [`Chunker`] gives the frames `playback::render` would give for the same
//! `Request`, a few at a time and as far as wanted, with everything that runs through the range (the
//! time-stretch of the segments, the compressor of the original) kept between the calls. Only the 5 ms ramps at the
//! very start and end are applied once.

use crate::config::StretchMode;
use crate::cut::Voice;
use crate::drc::{self, GainCurve};
use crate::playback::{read_resampled_part, render_second, resample_part, stretch_geometry, Plan, Request, Which, STRETCH_POST, STRETCH_PRE};
use crate::source::SampleSource;
use std::collections::HashMap;
use std::sync::Arc;

/// How far past the end of what is rendered the sources must be decoded (the stretch looks ahead a window and
/// the resampler a few samples), in seconds.
const LOOKAHEAD: f64 = 0.3;
/// Voices are looked up this much (seconds) wider than the chunk: their ramps of a few samples and the time
/// stretch's room before and after reach over the edges.
const PAD: f64 = 0.1;
/// Warm-up of the time-stretch of a segment that starts to be heard in the middle of the range (production
/// mode), seconds.
const WARMUP: f64 = 0.5;

/// A time-stretch (WSOLA) that can be run a piece at a time: the same windows, positions and sums as
/// `playback::wsola` over the whole input, but the input is read from the source as it is needed and the
/// output is handed out as it is produced. Indices are absolute (from the first input sample).
pub struct Wsola {
    w: usize,
    hs: usize,
    tol: i64,
    stride: usize,
    win: Vec<f32>,
    alpha: f64,
    len_in: i64,
    len_out: usize,
    /// Source frame of input sample 0.
    first: i64,
    prev: Option<i64>,
    k: usize,
    /// The second half of the last window, still to be added to the next one.
    tail: Vec<f32>,
    /// Output samples `base ..`.
    out: Vec<f32>,
    base: usize,
    /// The input read so far: samples `in_base ..`.
    inp: Vec<f32>,
    in_base: i64,
}

/// Input samples read from the source at a time.
const INPUT_BLOCK: usize = 1 << 16;

impl Wsola {
    /// A stretch of `len_in` samples of the source at `rate`, beginning at source frame `first`, to `len_out`
    /// samples (`playback::wsola(raw, len_out, rate)` for `raw` those `len_in` samples).
    pub fn new(rate: u32, first: i64, len_in: usize, len_out: usize) -> Self {
        let w = ((0.04 * rate as f64) as usize / 2 * 2).max(16);
        let win = (0..w).map(|i| (std::f32::consts::PI * i as f32 / w as f32).sin().powi(2)).collect();
        Self {
            w,
            hs: w / 2,
            tol: (0.01 * rate as f64) as i64,
            stride: if rate > 24_000 { 2 } else { 1 },
            win,
            alpha: len_in as f64 / len_out.max(1) as f64,
            len_in: len_in as i64,
            len_out,
            first,
            prev: None,
            k: 0,
            tail: vec![0.0; w / 2],
            out: Vec::new(),
            base: 0,
            inp: Vec::new(),
            in_base: 0,
        }
    }

    /// Input sample `i` (zero outside the input).
    fn at(&self, i: i64) -> f32 {
        if i < 0 || i >= self.len_in {
            return 0.0;
        }
        self.inp.get((i - self.in_base) as usize).copied().unwrap_or(0.0)
    }

    /// Makes sure the input samples `lo..hi` are in `inp`.
    fn ensure(&mut self, src: &dyn SampleSource, lo: i64, hi: i64) {
        let (lo, hi) = (lo.max(0), hi.min(self.len_in));
        if lo >= hi {
            return;
        }
        if lo >= self.in_base && hi <= self.in_base + self.inp.len() as i64 {
            return;
        }
        let n = (hi - lo).max(INPUT_BLOCK as i64).min(self.len_in - lo) as usize;
        self.inp.resize(n, 0.0);
        self.in_base = lo;
        src.read(self.first + lo, &mut self.inp, false);
    }

    /// Output samples produced so far (the next one to come).
    pub fn produced(&self) -> usize {
        self.base + self.out.len()
    }

    /// Stretched sample `j`: zero outside `0..len_out`. Only valid for what was produced and not dropped.
    pub fn get(&self, j: i64) -> f32 {
        if j < 0 || j as usize >= self.len_out {
            return 0.0;
        }
        let j = j as usize;
        if j < self.base { 0.0 } else { self.out.get(j - self.base).copied().unwrap_or(0.0) }
    }

    /// Forgets the output samples before `j`.
    pub fn drop_before(&mut self, j: usize) {
        let n = j.saturating_sub(self.base).min(self.out.len());
        self.out.drain(..n);
        self.base += n;
    }

    /// Produces output samples up to (at least) `upto`, or the end of the stretch.
    pub fn fill_to(&mut self, src: &dyn SampleSource, upto: usize) {
        let (w, hs, tol, stride) = (self.w, self.hs, self.tol, self.stride);
        while self.produced() < upto.min(self.len_out) {
            let nominal = (self.k * hs) as f64 * self.alpha;
            let pos = match self.prev {
                None => {
                    let p = nominal.round() as i64;
                    self.ensure(src, p, p + w as i64);
                    p
                }
                Some(p) => {
                    let natural = p + hs as i64;
                    let centre = nominal.round() as i64;
                    self.ensure(src, (centre - tol).min(natural), (centre + tol + w as i64).max(natural + w as i64));
                    let mut best = (f32::MIN, centre);
                    let mut d = -tol;
                    while d <= tol {
                        let cand = centre + d;
                        let (mut dot, mut energy) = (0f32, 1e-9f32);
                        let mut i = 0;
                        while i < w {
                            let c = self.at(cand + i as i64);
                            dot += c * self.at(natural + i as i64);
                            energy += c * c;
                            i += stride * 2;
                        }
                        let score = dot / energy.sqrt();
                        if score > best.0 {
                            best = (score, cand);
                        }
                        d += stride as i64;
                    }
                    best.1
                }
            };
            for i in 0..hs {
                let mut v = self.tail[i] + self.at(pos + i as i64) * self.win[i];
                if self.k == 0 {
                    // The first half window only got one frame: its sum of windows is below 1.
                    v /= self.win[i].max(0.05);
                }
                self.out.push(v);
            }
            for i in hs..w {
                self.tail[i - hs] = self.at(pos + i as i64) * self.win[i];
            }
            self.prev = Some(pos);
            self.k += 1;
        }
    }
}

/// The time-stretch of one segment's voice over the range, from frame `origin` of it (0: as `render` does).
struct Stretched {
    origin: usize,
    wsola: Wsola,
    /// Position of output sample 0 in the stretched signal, and the step per output sample.
    x0: f64,
    step: f64,
    /// Frame after the last one its voice can be heard at (it is dropped when the chunks are past it).
    until: usize,
}

impl Stretched {
    /// As `render_second` does for the whole buffer from `origin`.
    fn new(req: &Request, plan: Plan, src: &dyn SampleSource, offset: f64, origin: usize, n: usize, until: usize) -> Self {
        let rate = src.rate();
        let (t0, seconds) = if origin == 0 {
            (req.start + offset, req.seconds)
        } else {
            (req.start + offset + origin as f64 / req.out_rate as f64, (n - origin) as f64 / req.out_rate as f64)
        };
        let g = stretch_geometry(plan, t0, seconds, rate, req.out_rate);
        Self { origin, wsola: Wsola::new(rate, g.first, g.len_in.max(1), g.len_out), x0: g.x0, step: g.step, until }
    }

    /// The samples of frames `part` (absolute), as `render_second` returns them.
    fn render(&mut self, src: &dyn SampleSource, part: std::ops::Range<usize>) -> Vec<f32> {
        let local = part.start - self.origin..part.end - self.origin;
        let first = (self.x0 + local.start as f64 * self.step).floor() as i64;
        let last = (self.x0 + local.end.max(1).saturating_sub(1) as f64 * self.step).floor() as i64;
        let shift = first - 2;
        let hi = last + 3;
        // In steps, forgetting what is behind as it goes (catching up from the start must not keep it all).
        while hi > 0 && self.wsola.produced() < (hi as usize + 1).min(self.wsola.len_out) {
            let upto = (self.wsola.produced() + 16_384).min(hi as usize + 1);
            self.wsola.fill_to(src, upto);
            if shift > 0 {
                self.wsola.drop_before((shift as usize).min(self.wsola.produced().saturating_sub(1)));
            }
        }
        let raw: Vec<f32> = (shift..=hi).map(|j| self.wsola.get(j)).collect();
        let out = resample_part(&raw, self.x0, self.step, local.clone(), shift);
        // What is before the next call's window is not needed again.
        if shift > 0 {
            self.wsola.drop_before(shift as usize);
        }
        out
    }
}

/// Renders a `Request` in pieces. `req.seconds` is the whole range (the time to the end of the timeline for
/// continuous playback).
pub struct Chunker {
    req: Request,
    /// Frames of the whole range, and how many are done.
    n: usize,
    done: usize,
    ramp_in: bool,
    /// Every voice and the compressor run from the start of the range, as `render` does (and the work to catch
    /// up for a late one is done at once); otherwise they start shortly before they are heard.
    exact: bool,
    fade: usize,
    curve: Option<(GainCurve, f64)>,
    stretch: HashMap<usize, Stretched>,
    copies: HashMap<(usize, usize), (usize, Vec<f32>)>,
}

fn voice_key(v: Voice) -> (usize, usize) {
    match v {
        Voice::Segment(k) => (k, usize::MAX),
        Voice::Repeat { cut, copy } => (cut, copy),
    }
}

impl Chunker {
    /// `ramp_in`: the first 5 ms fade in (a stream that goes on from other sound does not). `exact`: see the field.
    pub fn new(req: Request, ramp_in: bool, exact: bool) -> Self {
        let n = (req.seconds * req.out_rate as f64).round().max(1.0) as usize;
        let fade = ((0.005 * req.out_rate as f64) as usize).min(n / 2).max(1);
        Self { req, n, done: 0, ramp_in, exact, fade, curve: None, stretch: HashMap::new(), copies: HashMap::new() }
    }

    /// Frames of the whole range.
    pub fn total(&self) -> usize {
        self.n
    }

    pub fn finished(&self) -> bool {
        self.done >= self.n
    }

    fn time(&self, i: usize) -> f64 {
        self.req.start + i as f64 / self.req.out_rate as f64
    }

    fn want(&self, i: usize) -> bool {
        match self.req.which {
            Which::Both => true,
            Which::Original => i == 0,
            Which::Second => i == 1,
        }
    }

    /// Whether the sources are decoded far enough for the next `frames` frames (otherwise rendering them would
    /// read silence).
    pub fn ready(&self, frames: usize) -> bool {
        let b = (self.done + frames).min(self.n);
        let (ta, tb) = (self.time(self.done), self.time(b) + LOOKAHEAD);
        let req = &self.req;
        let decoded = |src: &Arc<dyn SampleSource>, secs: f64| {
            let need = (secs * src.rate() as f64).ceil() as i64;
            let have = src.available();
            have >= need || src.len().is_some_and(|l| have >= l)
        };
        let fill = self.want(1) && req.tracks[1].is_some() && req.edit.fill_audible(ta - PAD, tb + PAD);
        if let Some(src) = req.tracks[0].as_ref().filter(|_| self.want(0) || fill) {
            if !decoded(src, tb) {
                return false;
            }
        }
        if let Some(src) = req.tracks[1].as_ref().filter(|_| self.want(1)) {
            for voice in req.edit.voices_in(ta - PAD, tb + PAD) {
                let t = tb + req.edit.voice_offset(voice);
                let t = if req.mode == StretchMode::Untouched { t } else { t * req.ratio };
                if !decoded(src, t) {
                    return false;
                }
            }
        }
        true
    }

    /// The next `count` frames (fewer at the end of the range).
    pub fn next(&mut self, count: usize) -> Vec<[f32; 2]> {
        let (a, b) = (self.done, (self.done + count).min(self.n));
        if a >= b {
            return Vec::new();
        }
        self.done = b;
        let req = &self.req;
        let len = b - a;
        let rate = req.out_rate as f64;
        let (ta, tb) = (self.time(a), self.time(b));
        let fill_heard = self.want(1) && req.tracks[1].is_some() && req.edit.fill_audible(ta - PAD, tb + PAD);
        let mut mono: [Option<Vec<f32>>; 2] = [None, None];
        let mut orig: Option<Vec<f32>> = None;
        if let Some(src) = req.tracks[0].as_ref().filter(|_| self.want(0) || fill_heard) {
            orig = Some(read_resampled_part(src.as_ref(), req.start, 1.0, a..b, req.out_rate));
        }
        if self.want(0) {
            mono[0] = if fill_heard { orig.clone() } else { orig.take() };
        }
        // One gain curve for the original's gain and compressor, for both uses: the original heard directly and
        // its fills. It runs from the pre-roll before the first sample that needs it (before the start of the range
        // in exact mode).
        let fx = req.edit.original_fx;
        let direct_fx = self.want(0) && !fx.is_neutral() && mono[0].is_some();
        let fills: Vec<f32> = if fill_heard && orig.is_some() { (0..len).map(|i| req.edit.fill_gain(req.start + (a + i) as f64 / rate)).collect() } else { Vec::new() };
        let mut gains: Vec<f32> = Vec::new();
        if let Some(mix) = req.tracks[0].as_ref().filter(|_| direct_fx || fills.iter().any(|f| *f > 0.0)) {
            gains = vec![1.0; len];
            for i in 0..len {
                if !(direct_fx || fills.get(i).is_some_and(|f| *f > 0.0)) {
                    continue;
                }
                let t = req.start + (a + i) as f64 / rate;
                let restart = match &self.curve {
                    None => true,
                    Some((_, last)) => !self.exact && t - last > 5.0 + drc::preroll_seconds(&fx),
                };
                if restart {
                    let at = if self.exact { req.start } else { t };
                    self.curve = Some((GainCurve::new(mix.clone(), &fx, GainCurve::preroll_sample(mix.rate(), at, &fx)), t));
                }
                let (curve, last) = self.curve.as_mut().unwrap();
                gains[i] = curve.gain_at(t);
                *last = t;
            }
            if direct_fx {
                if let Some(m) = mono[0].as_mut() {
                    for (v, g) in m.iter_mut().zip(&gains) {
                        *v *= g;
                    }
                }
            }
        }
        if let Some(src) = req.tracks[1].as_ref().filter(|_| self.want(1)) {
            let mut sum = vec![0f32; len];
            let plan = req.plan();
            for voice in req.edit.voices_in(ta - PAD, tb + PAD) {
                let (lo, hi) = req.edit.voice_range(voice);
                let (pre, post) = match (plan, voice) {
                    (Some(_), Voice::Repeat { .. }) => (STRETCH_PRE, STRETCH_POST),
                    _ => (0.0, 0.0),
                };
                let from = (((lo - req.start - pre) * rate).floor() - 2.0).clamp(0.0, self.n as f64) as usize;
                let to = (((hi - req.start + post) * rate).ceil() + 3.0).clamp(0.0, self.n as f64) as usize;
                let (s, e) = (from.max(a), to.min(b));
                if s >= e {
                    continue;
                }
                let offset = req.edit.voice_offset(voice);
                let buf: Vec<f32> = match (plan, voice) {
                    (Some(plan), Voice::Segment(k)) => {
                        let st = self.stretch.entry(k).or_insert_with(|| {
                            let origin = if self.exact { 0 } else { a.saturating_sub((WARMUP * rate) as usize) };
                            Stretched::new(req, plan, src.as_ref(), offset, origin, self.n, to)
                        });
                        // A voice that is heard from the middle of the range, in exact mode, runs from its start.
                        st.render(src.as_ref(), s..e)
                    }
                    (Some(_), Voice::Repeat { .. }) => {
                        let (base, buf) = self.copies.entry(voice_key(voice)).or_insert_with(|| (from, render_second(req, src.as_ref(), offset, from..to, false)));
                        buf[s - *base..e - *base].to_vec()
                    }
                    _ => render_second(req, src.as_ref(), offset, s..e, false),
                };
                for i in s..e {
                    let g = req.edit.voice_gain(voice, req.start + i as f64 / rate);
                    sum[i - a] += buf[i - s] * g as f32;
                }
            }
            if let Some(orig) = orig.as_ref().filter(|_| fill_heard) {
                for (i, (o, v)) in sum.iter_mut().zip(orig).enumerate() {
                    if fills[i] > 0.0 {
                        *o += v * fills[i] * gains[i];
                    }
                }
            }
            mono[1] = Some(sum);
        }
        // Voices and copies that are behind are not needed any more.
        self.copies.retain(|_, (base, buf)| *base + buf.len() > b);
        self.stretch.retain(|_, st| st.until > b);
        let (n, fade) = (self.n, self.fade);
        let ramp_in = self.ramp_in;
        let ramp = |i: usize| -> f32 {
            let d = if ramp_in { i.min(n - 1 - i) } else { n - 1 - i };
            if d >= fade { 1.0 } else { (d as f32 + 0.5) / fade as f32 }
        };
        let get = |k: usize, i: usize| mono[k].as_ref().map_or(0.0, |v| v[i]);
        (0..len)
            .map(|j| {
                let g = ramp(a + j);
                let (l, r) = match req.which {
                    Which::Both if req.split => (get(0, j), get(1, j)),
                    Which::Both => {
                        let m = 0.5 * (get(0, j) + get(1, j));
                        (m, m)
                    }
                    Which::Original => (get(0, j), get(0, j)),
                    Which::Second => (get(1, j), get(1, j)),
                };
                [(l * g).clamp(-1.0, 1.0), (r * g).clamp(-1.0, 1.0)]
            })
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::cut::{Edit, GapFill, GapMode, JoinKind};
    use crate::drc::OriginalFx;
    use crate::playback::render;

    /// A deterministic mix of tones and noise at `rate`, `secs` long.
    pub struct Mix {
        pub id: u64,
        pub rate: u32,
        pub secs: i64,
        pub seed: f64,
    }

    impl Mix {
        pub fn sample(&self, n: i64) -> f32 {
            if n < 0 || n >= self.secs * self.rate as i64 {
                return 0.0;
            }
            let t = n as f64 / self.rate as f64;
            let h = ((n as u64).wrapping_mul(2654435761).wrapping_add(self.id) >> 7) % 2000;
            let noise = (h as f64 / 1000.0 - 1.0) * 0.05;
            let env = 0.6 + 0.4 * (t * 1.7 + self.seed).sin();
            ((t * (180.0 + self.seed * 20.0) * std::f64::consts::TAU).sin() * 0.25 * env
                + (t * (433.0 + self.seed * 7.0) * std::f64::consts::TAU).sin() * 0.15
                + (t * 1211.0 * std::f64::consts::TAU).sin() * 0.05 * (1.0 + (t * 0.3).sin())
                + noise) as f32
        }
    }

    impl SampleSource for Mix {
        fn id(&self) -> u64 {
            self.id
        }
        fn rate(&self) -> u32 {
            self.rate
        }
        fn len(&self) -> Option<i64> {
            Some(self.secs * self.rate as i64)
        }
        fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                *o = self.sample(start + i as i64);
            }
            true
        }
        fn version(&self) -> u64 {
            0
        }
    }

    fn tracks() -> [Option<Arc<dyn SampleSource>>; 2] {
        [Some(Arc::new(Mix { id: 1, rate: 16_000, secs: 60, seed: 0.0 })), Some(Arc::new(Mix { id: 2, rate: 16_000, secs: 60, seed: 1.0 }))]
    }

    /// An edit with every kind of join in 1.0 .. 4.0 s: a repeat gap, an overlap, a gap filled from the original
    /// (with the compressor on), a joined cut and a seamless one.
    pub fn busy_edit() -> Edit {
        let mut e = Edit::new(0.05);
        let rep = GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.03, repeats: 3, ..GapFill::default() };
        let org = GapFill { mode: GapMode::Original, crossfade: 0.05, ..GapFill::default() };
        let sil = GapFill::default();
        for (t, fill) in [(1.3, rep), (2.0, sil), (2.6, org), (3.2, sil), (3.6, sil)] {
            e.split(t, 0.01, fill).unwrap();
        }
        // 0: repeat gap of 0.3 s; 1: overlap of 0.1 s; 2: gap filled from the original; 3: joined; 4: seamless.
        e.offsets[1] = e.offsets[0] - 0.3;
        e.offsets[2] = e.offsets[1] + 0.1;
        e.offsets[3] = e.offsets[2] - 0.35;
        e.offsets[5] = e.offsets[4];
        e.resume[3] += 0.05;
        e.offsets[4] = e.offsets[3] + 0.05;
        e.original_fx = OriginalFx { drc: true, gain_db: 2.0, ..OriginalFx::default() };
        e
    }

    pub fn request(mode: StretchMode, which: Which, split: bool, edit: Edit) -> Request {
        Request { tracks: tracks(), start: 0.9, seconds: 3.4, out_rate: 48_000, which, edit, ratio: 0.97, mode, split }
    }

    fn assert_same(whole: &[[f32; 2]], got: &[[f32; 2]], what: &str) {
        assert_eq!(whole.len(), got.len(), "{what}: length");
        let mut worst = (0f32, 0usize);
        for (i, (a, b)) in whole.iter().zip(got).enumerate() {
            for c in 0..2 {
                let d = (a[c] - b[c]).abs();
                if d > worst.0 {
                    worst = (d, i);
                }
            }
        }
        assert!(worst.0 < 1e-4, "{what}: differs by {} at frame {}", worst.0, worst.1);
    }

    fn chunked(req: &Request, size: usize, exact: bool) -> Vec<[f32; 2]> {
        let mut c = Chunker::new(req.clone(), true, exact);
        let mut out = Vec::new();
        while !c.finished() {
            let part = c.next(size);
            assert!(part.len() <= size && !part.is_empty());
            out.extend(part);
        }
        assert!(c.next(size).is_empty());
        out
    }

    #[test]
    fn the_test_edit_has_every_kind_of_join() {
        let e = busy_edit();
        let kinds: Vec<JoinKind> = e.joins().iter().map(|j| j.kind).collect();
        assert_eq!(kinds[0], JoinKind::Gap, "{kinds:?}");
        assert_eq!(kinds[1], JoinKind::Overlap, "{kinds:?}");
        assert_eq!(kinds[2], JoinKind::Gap, "{kinds:?}");
        assert_eq!(kinds[3], JoinKind::Joined, "{kinds:?}");
        assert!(e.joins()[0].repeat.is_some());
        assert!(e.fill_audible(2.6, 3.0));
    }

    #[test]
    fn chunks_are_the_same_as_one_render_in_every_stretch_mode() {
        for mode in [StretchMode::Untouched, StretchMode::Resample, StretchMode::TimeStretch] {
            for (which, split) in [(Which::Second, false), (Which::Both, false), (Which::Both, true), (Which::Original, false)] {
                let req = request(mode, which, split, busy_edit());
                let whole = render(&req);
                for size in [1531, 6000, 48_000, 200_000] {
                    assert_same(&whole, &chunked(&req, size, true), &format!("{mode:?} {which:?} split {split} chunk {size}"));
                }
            }
        }
    }

    #[test]
    fn chunks_are_the_same_as_one_render_with_a_pitch_shift() {
        for mode in [StretchMode::Untouched, StretchMode::Resample] {
            for cents in [-80.0, 150.0] {
                let mut edit = busy_edit();
                edit.pitch_cents = cents;
                for (which, split) in [(Which::Second, false), (Which::Both, true)] {
                    let req = request(mode, which, split, edit.clone());
                    assert!(req.plan().is_some());
                    let whole = render(&req);
                    for size in [1531, 48_000, 200_000] {
                        assert_same(&whole, &chunked(&req, size, true), &format!("{mode:?} {cents} cents {which:?} chunk {size}"));
                    }
                }
            }
        }
    }

    #[test]
    fn tiny_chunks_are_the_same_too() {
        for mode in [StretchMode::Untouched, StretchMode::TimeStretch] {
            let mut req = request(mode, Which::Both, true, busy_edit());
            req.start = 1.2;
            req.seconds = 0.5;
            let whole = render(&req);
            for size in [1, 97, 480] {
                assert_same(&whole, &chunked(&req, size, true), &format!("{mode:?} chunk {size}"));
            }
        }
    }

    #[test]
    fn plain_edit_and_a_range_inside_one_segment() {
        for mode in [StretchMode::Untouched, StretchMode::Resample, StretchMode::TimeStretch] {
            let req = request(mode, Which::Both, false, Edit::new(-0.12));
            assert_same(&render(&req), &chunked(&req, 7777, true), &format!("{mode:?}"));
        }
    }

    #[test]
    fn without_exact_the_stretch_starts_near_where_it_is_heard() {
        // The segments' stretch starts shortly before they are heard (no catching up from the start of the
        // range): not the same samples, but the same sound (level and pitch).
        let req = request(StretchMode::TimeStretch, Which::Second, false, busy_edit());
        let whole = render(&req);
        let got = chunked(&req, 6000, false);
        assert_eq!(whole.len(), got.len());
        let rms = |v: &[[f32; 2]]| (v.iter().map(|s| s[1] * s[1]).sum::<f32>() / v.len() as f32).sqrt();
        assert!((rms(&whole) - rms(&got)).abs() < 0.1 * rms(&whole), "{} vs {}", rms(&whole), rms(&got));
        // (The comparison of the exact mode is sensitive: this one is not the same sample for sample.)
        let worst = whole.iter().zip(&got).map(|(a, b)| (a[1] - b[1]).abs()).fold(0f32, f32::max);
        eprintln!("non-exact worst difference {worst}");
        assert!(worst > 1e-4);
    }

    #[test]
    fn waits_for_what_is_not_decoded() {
        use std::sync::atomic::{AtomicI64, Ordering};
        struct Growing(Mix, AtomicI64);
        impl SampleSource for Growing {
            fn id(&self) -> u64 {
                9
            }
            fn rate(&self) -> u32 {
                self.0.rate
            }
            fn len(&self) -> Option<i64> {
                Some(self.0.secs * self.0.rate as i64)
            }
            fn available(&self) -> i64 {
                self.1.load(Ordering::Relaxed)
            }
            fn read(&self, start: i64, out: &mut [f32], wait: bool) -> bool {
                self.0.read(start, out, wait)
            }
            fn version(&self) -> u64 {
                0
            }
        }
        let g = Arc::new(Growing(Mix { id: 3, rate: 16_000, secs: 10, seed: 0.0 }, AtomicI64::new(2 * 16_000)));
        let src: Arc<dyn SampleSource> = g.clone();
        let req = Request { tracks: [None, Some(src)], start: 0.0, seconds: 5.0, out_rate: 48_000, which: Which::Second, edit: Edit::new(0.0), ratio: 1.0, mode: StretchMode::Untouched, split: false };
        let mut c = Chunker::new(req, true, false);
        let step = 6000;
        let mut got = 0;
        while c.ready(step) {
            got += c.next(step).len();
        }
        // Rendered up to the decoded end less the look-ahead, and no further.
        assert!(got as f64 / 48_000.0 > 1.4 && (got as f64 / 48_000.0) < 2.0, "{got}");
        g.1.store(10 * 16_000, Ordering::Relaxed);
        assert!(c.ready(step));
    }

    /// `cargo test bench_render_time -- --ignored --nocapture`: how long rendering 1 s of sound takes.
    #[test]
    #[ignore]
    fn bench_render_time() {
        use std::time::Instant;
        for (name, edit) in [("one segment", Edit::new(0.05)), ("busy edit (5 cuts, repeat, overlap, fill with compressor)", busy_edit())] {
            for mode in [StretchMode::Untouched, StretchMode::Resample, StretchMode::TimeStretch] {
                let mut req = request(mode, Which::Both, true, edit.clone());
                // 48 kHz sources (the most common case; the time-stretch costs more at higher rates).
                req.tracks = [Some(Arc::new(Mix { id: 1, rate: 48_000, secs: 60, seed: 0.0 })), Some(Arc::new(Mix { id: 2, rate: 48_000, secs: 60, seed: 1.0 }))];
                req.start = 0.9;
                req.seconds = 20.0;
                let t = Instant::now();
                let whole = render(&req);
                let whole_s = t.elapsed().as_secs_f64();
                let mut c = Chunker::new(req.clone(), true, false);
                let t = Instant::now();
                let mut n = 0;
                while !c.finished() {
                    n += c.next(6000).len();
                }
                let chunk_s = t.elapsed().as_secs_f64();
                let secs = n as f64 / 48_000.0;
                println!(
                    "{name}, {mode:?}: render() {:.1} ms per second of sound ({} frames), chunks of 125 ms {:.1} ms per second",
                    whole_s / secs * 1000.0,
                    whole.len(),
                    chunk_s / secs * 1000.0
                );
            }
        }
    }
}
