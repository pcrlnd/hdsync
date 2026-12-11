//! Min / max summaries of the sources for the waveform pane.
//!
//! A source is summarised in two levels, 256-sample blocks and, on top of them, 16384-sample blocks, each
//! holding the lowest and the highest sample as `i16` (4 bytes per block). Zoomed out, a column that spans
//! seconds is answered from a few coarse blocks plus fine blocks and exact samples at both ends.

use crate::source::SampleSource;
use rayon::prelude::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

/// Samples per fine block.
const L0: usize = 256;
/// Fine blocks per coarse block (16384 samples).
const L1_BLOCKS: usize = 64;
/// Samples read at once for the exact parts at the ends of a range.
const EXACT_CHUNK: usize = 1024;

/// What a range of samples looks like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Span {
    /// Part of the range is not decoded yet.
    Pending,
    /// The range lies outside the file.
    Empty,
    /// Lowest and highest sample.
    Range(f32, f32),
}

#[derive(Default)]
struct Levels {
    /// Lowest and highest sample of each block of `L0` samples.
    l0: Vec<[i16; 2]>,
    /// The same for each block of `L0 * L1_BLOCKS` samples.
    l1: Vec<[i16; 2]>,
}

/// The summary of one source; grows as the source is decoded.
#[derive(Default)]
pub struct Summary {
    levels: RwLock<Levels>,
}

fn quant_lo(v: f32) -> i16 {
    (v * 32768.0).floor().clamp(-32768.0, 32767.0) as i16
}

fn quant_hi(v: f32) -> i16 {
    (v * 32768.0).ceil().clamp(-32768.0, 32767.0) as i16
}

fn fold(blocks: &[[i16; 2]], acc: &mut [i16; 2]) {
    for b in blocks {
        acc[0] = acc[0].min(b[0]);
        acc[1] = acc[1].max(b[1]);
    }
}

impl Summary {
    /// Summarises the whole blocks decoded since the last call.
    pub fn extend(&self, src: &dyn SampleSource) {
        let target = src.available().max(0) as usize / L0;
        let have = self.levels.read().unwrap().l0.len();
        if target <= have {
            return;
        }
        let starts: Vec<usize> = (have..target).step_by(L1_BLOCKS).collect();
        let parts: Vec<Vec<[i16; 2]>> = starts
            .par_iter()
            .map(|&b0| {
                let n = (target - b0).min(L1_BLOCKS);
                let mut buf = vec![0f32; n * L0];
                src.read((b0 * L0) as i64, &mut buf, false);
                buf.chunks_exact(L0)
                    .map(|block| {
                        let (mn, mx) = block.iter().fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
                        [quant_lo(mn), quant_hi(mx)]
                    })
                    .collect()
            })
            .collect();
        let mut lv = self.levels.write().unwrap();
        if lv.l0.len() != have {
            return; // somebody else extended it meanwhile
        }
        for p in parts {
            lv.l0.extend(p);
        }
        while (lv.l1.len() + 1) * L1_BLOCKS <= lv.l0.len() {
            let j = lv.l1.len();
            let mut acc = [i16::MAX, i16::MIN];
            fold(&lv.l0[j * L1_BLOCKS..(j + 1) * L1_BLOCKS], &mut acc);
            lv.l1.push(acc);
        }
    }

    /// Lowest and highest sample of `src` in `lo..hi` (sample indices; outside the file counts as nothing).
    pub fn range(&self, src: &dyn SampleSource, lo: i64, hi: i64) -> Span {
        let avail = src.available();
        let len = src.len().unwrap_or(avail);
        let (lo, hi) = (lo.max(0), hi.min(len));
        if hi <= lo {
            return Span::Empty;
        }
        if hi > avail {
            return Span::Pending;
        }
        let lv = self.levels.read().unwrap();
        let done = (lv.l0.len() * L0) as i64;
        // Whole fine blocks inside the range and the summarised part.
        let first = (lo + L0 as i64 - 1) / L0 as i64;
        let last = hi.min(done) / L0 as i64;
        let mut acc = [i16::MAX, i16::MIN];
        let mut exact = (f32::MAX, f32::MIN);
        let mut read_exact = |a: i64, b: i64| -> bool {
            let mut buf = [0f32; EXACT_CHUNK];
            let mut at = a;
            while at < b {
                let n = ((b - at) as usize).min(EXACT_CHUNK);
                if !src.read(at, &mut buf[..n], false) {
                    return false;
                }
                for &v in &buf[..n] {
                    exact.0 = exact.0.min(v);
                    exact.1 = exact.1.max(v);
                }
                at += n as i64;
            }
            true
        };
        if last <= first {
            if !read_exact(lo, hi) {
                return Span::Pending;
            }
        } else {
            let (i0, i1) = (first as usize, last as usize);
            if !read_exact(lo, first * L0 as i64) || !read_exact(last * L0 as i64, hi) {
                return Span::Pending;
            }
            let c0 = i0.div_ceil(L1_BLOCKS);
            let c1 = i1 / L1_BLOCKS;
            if c1 > c0 {
                fold(&lv.l0[i0..c0 * L1_BLOCKS], &mut acc);
                fold(&lv.l1[c0..c1], &mut acc);
                fold(&lv.l0[c1 * L1_BLOCKS..i1], &mut acc);
            } else {
                fold(&lv.l0[i0..i1], &mut acc);
            }
        }
        let mut mn = exact.0;
        let mut mx = exact.1;
        if acc[0] <= acc[1] {
            mn = mn.min(acc[0] as f32 / 32768.0);
            mx = mx.max(acc[1] as f32 / 32768.0);
        }
        Span::Range(mn, mx)
    }
}

/// The summaries of all open sources, by source id.
#[derive(Default)]
pub struct WaveCache {
    map: Mutex<HashMap<u64, Arc<Summary>>>,
}

impl WaveCache {
    pub fn summary(&self, id: u64) -> Arc<Summary> {
        self.map.lock().unwrap().entry(id).or_default().clone()
    }

    pub fn forget(&self, id: u64) {
        self.map.lock().unwrap().remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source with a known, irregular signal; decoded up to `avail`.
    struct Test {
        avail: i64,
    }

    fn value(i: i64) -> f32 {
        // Integer-valued i16 samples so the summaries are exact.
        (((i * 7919) % 20011) - 10005) as f32 / 32768.0
    }

    impl SampleSource for Test {
        fn id(&self) -> u64 {
            1
        }
        fn rate(&self) -> u32 {
            48000
        }
        fn len(&self) -> Option<i64> {
            Some(1_000_000)
        }
        fn available(&self) -> i64 {
            self.avail
        }
        fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
            for (k, o) in out.iter_mut().enumerate() {
                let i = start + k as i64;
                *o = if i >= 0 && i < self.avail { value(i) } else { 0.0 };
            }
            start + out.len() as i64 <= self.avail
        }
        fn version(&self) -> u64 {
            0
        }
    }

    fn brute(lo: i64, hi: i64) -> (f32, f32) {
        let (lo, hi) = (lo.max(0), hi.min(1_000_000));
        (lo..hi).fold((f32::MAX, f32::MIN), |(a, b), i| (a.min(value(i)), b.max(value(i))))
    }

    #[test]
    fn ranges_match_brute_force() {
        let src = Test { avail: 1_000_000 };
        let s = Summary::default();
        s.extend(&src);
        for (lo, hi) in [(0, 1), (5, 300), (100, 20_000), (17, 400_000), (-500, 700), (123_456, 999_999), (999_000, 2_000_000), (1000, 1000 + 16384 * 3)] {
            let Span::Range(a, b) = s.range(&src, lo, hi) else { panic!("no range for {lo}..{hi}") };
            assert_eq!((a, b), brute(lo, hi), "{lo}..{hi}");
        }
        assert_eq!(s.range(&src, 1_000_000, 1_000_100), Span::Empty);
        assert_eq!(s.range(&src, -100, 0), Span::Empty);
    }

    #[test]
    fn undecoded_is_pending_and_grows() {
        let s = Summary::default();
        let early = Test { avail: 50_000 };
        s.extend(&early);
        assert!(matches!(s.range(&early, 40_000, 49_000), Span::Range(..)));
        assert_eq!(s.range(&early, 40_000, 60_000), Span::Pending);
        let later = Test { avail: 100_000 };
        s.extend(&later);
        let Span::Range(a, b) = s.range(&later, 40_000, 60_000) else { panic!() };
        assert_eq!((a, b), brute(40_000, 60_000));
    }
}
