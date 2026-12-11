//! Playback, as in compare2: P plays only the second track, O both tracks
//! mixed, L the original on the left and the second track on the right (the
//! second track delayed and stretched as shown), Shift+P only the original.

use crate::config::StretchMode;
use crate::cut::Edit;
use crate::drc::GainCurve;
use crate::source::SampleSource;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Default playback length in seconds.
pub const DEFAULT_SECONDS: f64 = 5.0;


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Which {
    Both,
    Original,
    Second,
}

pub struct Request {
    pub tracks: [Option<Arc<dyn SampleSource>>; 2],
    /// Position on the original, seconds.
    pub start: f64,
    pub seconds: f64,
    pub out_rate: u32,
    pub which: Which,
    /// The segments of the second track: segment `k` is read at `(t + offsets[k]) * ratio` (`t + offsets[k]` when untouched).
    pub edit: Edit,
    pub ratio: f64,
    pub mode: StretchMode,
    /// Both tracks: original left, second right (true, like compare2) or both mixed in the middle.
    pub split: bool,
}

/// Stereo frames at `out_rate`.
pub fn render(req: &Request) -> Vec<[f32; 2]> {
    let n = (req.seconds * req.out_rate as f64).round().max(1.0) as usize;
    let want = |i: usize| match req.which {
        Which::Both => true,
        Which::Original => i == 0,
        Which::Second => i == 1,
    };
    let mut mono: [Option<Vec<f32>>; 2] = [None, None];
    // The original is also needed for the fills of gaps, when the second track is played.
    let fill_heard = want(1) && req.tracks[1].is_some() && req.edit.fill_audible(req.start, req.start + req.seconds);
    let mut orig: Option<Vec<f32>> = None;
    if let Some(src) = req.tracks[0].as_ref().filter(|_| want(0) || fill_heard) {
        orig = Some(read_resampled(src.as_ref(), req.start, 1.0, n, req.out_rate));
    }
    if want(0) {
        mono[0] = if fill_heard { orig.clone() } else { orig.take() };
    }
    if let Some(src) = req.tracks[1].as_ref().filter(|_| want(1)) {
        // Every segment that is audible somewhere in this stretch, with its gain at each sample.
        let mut sum = vec![0f32; n];
        for k in req.edit.segments_in(req.start, req.start + req.seconds) {
            let buf = render_second(req, src.as_ref(), req.edit.offsets[k], n);
            for (i, (o, v)) in sum.iter_mut().zip(&buf).enumerate() {
                let g = req.edit.gain(k, req.start + i as f64 / req.out_rate as f64);
                *o += v * g as f32;
            }
        }
        if let (Some(orig), Some(mix)) = (orig.as_ref().filter(|_| fill_heard), req.tracks[0].as_ref()) {
            // The compressor of the fills runs over the original's mixdown from the pre-roll before the start (it
            // catches up on the first fill sample), so its state has settled by the time the fill is heard.
            let fx = req.edit.original_fx;
            let from = GainCurve::preroll_sample(mix.rate(), req.start, &fx);
            let mut curve = GainCurve::new(mix.clone(), &fx, from);
            for (i, (o, v)) in sum.iter_mut().zip(orig).enumerate() {
                let t = req.start + i as f64 / req.out_rate as f64;
                let fill = req.edit.fill_gain(t);
                if fill > 0.0 {
                    *o += v * fill * curve.gain_at(t);
                }
            }
        }
        mono[1] = Some(sum);
    }
    let fade = ((0.005 * req.out_rate as f64) as usize).min(n / 2).max(1);
    let ramp = |i: usize| -> f32 {
        let d = i.min(n - 1 - i);
        if d >= fade { 1.0 } else { (d as f32 + 0.5) / fade as f32 }
    };
    let get = |k: usize, i: usize| mono[k].as_ref().map_or(0.0, |v| v[i]);
    (0..n)
        .map(|i| {
            let g = ramp(i);
            let (l, r) = match req.which {
                Which::Both if req.split => (get(0, i), get(1, i)),
                Which::Both => {
                    let m = 0.5 * (get(0, i) + get(1, i));
                    (m, m)
                }
                Which::Original => (get(0, i), get(0, i)),
                Which::Second => (get(1, i), get(1, i)),
            };
            [(l * g).clamp(-1.0, 1.0), (r * g).clamp(-1.0, 1.0)]
        })
        .collect()
}

/// The second track read with one offset, as `n` mono samples at `out_rate`.
fn render_second(req: &Request, src: &dyn SampleSource, offset: f64, n: usize) -> Vec<f32> {
    let t0 = req.start + offset;
    match req.mode {
        StretchMode::Untouched => read_resampled(src, t0, 1.0, n, req.out_rate),
        StretchMode::Resample => read_resampled(src, t0 * req.ratio, req.ratio, n, req.out_rate),
        StretchMode::TimeStretch => {
            // Read at the source's rate, stretch to the output length, then resample.
            let rate = src.rate();
            let len_out = (req.seconds * rate as f64).round() as usize + 8;
            let len_in = (len_out as f64 * req.ratio).round() as usize;
            let first = (t0 * req.ratio * rate as f64).floor() as i64;
            let mut raw = vec![0f32; len_in.max(1)];
            src.read(first, &mut raw, true);
            let stretched = wsola(&raw, len_out, rate);
            let frac = t0 * req.ratio * rate as f64 - first as f64;
            resample(&stretched, frac / req.ratio, rate as f64 / req.out_rate as f64, n)
        }
    }
}

/// `n` samples at `out_rate`, starting at `t0` seconds of `src` and advancing `speed` seconds of it per second.
fn read_resampled(src: &dyn SampleSource, t0: f64, speed: f64, n: usize, out_rate: u32) -> Vec<f32> {
    let rate = src.rate() as f64;
    let pos = t0 * rate;
    let first = pos.floor() as i64 - 2;
    let step = speed * rate / out_rate as f64;
    let len = (n as f64 * step).ceil() as usize + 6;
    let mut raw = vec![0f32; len];
    src.read(first, &mut raw, true);
    resample(&raw, pos - first as f64, step, n)
}

/// Catmull-Rom interpolation of `raw` at `x0 + i * step` for `i` in `0..n`.
fn resample(raw: &[f32], x0: f64, step: f64, n: usize) -> Vec<f32> {
    let at = |i: i64| -> f32 { if i >= 0 && (i as usize) < raw.len() { raw[i as usize] } else { 0.0 } };
    (0..n)
        .map(|i| {
            let x = x0 + i as f64 * step;
            let k = x.floor() as i64;
            let t = (x - k as f64) as f32;
            let (p0, p1, p2, p3) = (at(k - 1), at(k), at(k + 1), at(k + 2));
            p1 + 0.5 * t * (p2 - p0 + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)))
        })
        .collect()
}

/// Time-stretch without pitch change (WSOLA): `input` becomes `out_len` samples long.
pub fn wsola(input: &[f32], out_len: usize, rate: u32) -> Vec<f32> {
    let w = ((0.04 * rate as f64) as usize / 2 * 2).max(16);
    let hs = w / 2;
    let tol = (0.01 * rate as f64) as i64;
    // Coarser search at high rates: the waveform is oversampled for this purpose.
    let stride = if rate > 24_000 { 2 } else { 1 };
    let win: Vec<f32> = (0..w).map(|i| (std::f32::consts::PI * i as f32 / w as f32).sin().powi(2)).collect();
    let get = |i: i64| -> f32 { if i >= 0 && (i as usize) < input.len() { input[i as usize] } else { 0.0 } };
    let alpha = input.len() as f64 / out_len.max(1) as f64;
    let mut out = vec![0f32; out_len + 2 * w];
    let mut prev: Option<i64> = None;
    let mut k = 0usize;
    while k * hs < out_len + hs {
        let nominal = (k * hs) as f64 * alpha;
        let pos = match prev {
            None => nominal.round() as i64,
            Some(p) => {
                let natural = p + hs as i64;
                let centre = nominal.round() as i64;
                let mut best = (f32::MIN, centre);
                let mut d = -tol;
                while d <= tol {
                    let cand = centre + d;
                    let (mut dot, mut energy) = (0f32, 1e-9f32);
                    let mut i = 0;
                    while i < w {
                        let c = get(cand + i as i64);
                        dot += c * get(natural + i as i64);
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
        for (i, wv) in win.iter().enumerate() {
            out[k * hs + i] += get(pos + i as i64) * wv;
        }
        prev = Some(pos);
        k += 1;
    }
    // The first half window only got one frame: its sum of windows is below 1.
    for (i, o) in out.iter_mut().take(hs).enumerate() {
        *o /= win[i].max(0.05);
    }
    out.truncate(out_len);
    out
}

struct Shared {
    frames: Mutex<Option<Arc<Vec<[f32; 2]>>>>,
    pos: AtomicUsize,
    /// Master volume as the bits of a linear `f32` gain; read by the audio callback, so changes act at once.
    volume: AtomicU32,
}

/// The audio output: one stream on the default device, kept open once used.
pub struct Player {
    _stream: cpal::Stream,
    rate: u32,
    shared: Arc<Shared>,
}

impl Player {
    pub fn open() -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or("no audio output device")?;
        let config = device.default_output_config().map_err(|e| format!("audio output: {e}"))?;
        let rate = config.sample_rate();
        let shared = Arc::new(Shared { frames: Mutex::new(None), pos: AtomicUsize::new(0), volume: AtomicU32::new(1.0f32.to_bits()) });
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, config.into(), shared.clone()),
            cpal::SampleFormat::I16 => build::<i16>(&device, config.into(), shared.clone()),
            cpal::SampleFormat::I32 => build::<i32>(&device, config.into(), shared.clone()),
            cpal::SampleFormat::U16 => build::<u16>(&device, config.into(), shared.clone()),
            cpal::SampleFormat::F64 => build::<f64>(&device, config.into(), shared.clone()),
            f => return Err(format!("unsupported audio output format {f}")),
        }?;
        stream.play().map_err(|e| format!("audio output: {e}"))?;
        Ok(Self { _stream: stream, rate, shared })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn play(&self, frames: Vec<[f32; 2]>) {
        let mut slot = self.shared.frames.lock().unwrap();
        self.shared.pos.store(0, Ordering::Relaxed);
        *slot = Some(Arc::new(frames));
    }

    /// Sets the master volume in dB (at most 0), effective at once, also while playing.
    pub fn set_volume_db(&self, db: f32) {
        let gain = if db.is_finite() { 10f32.powf(db.min(0.0) / 20.0) } else { 1.0 };
        self.shared.volume.store(gain.to_bits(), Ordering::Relaxed);
    }

    /// Sets the master gain to 0 (mute), effective at once; `set_volume_db` undoes it.
    pub fn set_silent(&self) {
        self.shared.volume.store(0f32.to_bits(), Ordering::Relaxed);
    }

    pub fn stop(&self) {
        *self.shared.frames.lock().unwrap() = None;
    }

    /// Seconds played so far, while playing.
    pub fn position(&self) -> Option<f64> {
        let slot = self.shared.frames.lock().unwrap();
        let len = slot.as_ref()?.len();
        let pos = self.shared.pos.load(Ordering::Relaxed);
        (pos < len).then(|| pos as f64 / self.rate as f64)
    }
}

fn build<T>(device: &cpal::Device, config: cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = config.channels as usize;
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let frames = shared.frames.try_lock().ok().and_then(|f| f.clone());
                let mut pos = shared.pos.load(Ordering::Relaxed);
                let vol = f32::from_bits(shared.volume.load(Ordering::Relaxed));
                for out in data.chunks_mut(channels.max(1)) {
                    let f = frames.as_ref().and_then(|v| v.get(pos)).copied();
                    if f.is_some() {
                        pos += 1;
                    }
                    let [l, r] = f.unwrap_or([0.0, 0.0]);
                    for (c, s) in out.iter_mut().enumerate() {
                        let v = match (channels, c) {
                            (1, _) => 0.5 * (l + r),
                            (_, 0) => l,
                            (_, 1) => r,
                            _ => 0.0,
                        };
                        *s = T::from_sample(v * vol);
                    }
                }
                if frames.is_some() {
                    shared.pos.store(pos, Ordering::Relaxed);
                }
            },
            |e| eprintln!("audio output: {e}"),
            None,
        )
        .map_err(|e| format!("audio output: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::{GapFill, GapMode};

    struct Sine {
        rate: u32,
        freq: f64,
    }

    impl SampleSource for Sine {
        fn id(&self) -> u64 {
            1
        }
        fn rate(&self) -> u32 {
            self.rate
        }
        fn len(&self) -> Option<i64> {
            Some(self.rate as i64 * 60)
        }
        fn read(&self, start: i64, out: &mut [f32], _wait: bool) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                let t = (start + i as i64) as f64 / self.rate as f64;
                *o = if t >= 0.0 { (t * self.freq * std::f64::consts::TAU).sin() as f32 * 0.5 } else { 0.0 };
            }
            true
        }
        fn version(&self) -> u64 {
            0
        }
    }

    /// Frequency from the zero crossings.
    fn freq(v: &[f32], rate: u32) -> f64 {
        let crossings = v.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        crossings as f64 * rate as f64 / v.len() as f64
    }

    fn request(mode: StretchMode, which: Which) -> Request {
        let src: Arc<dyn SampleSource> = Arc::new(Sine { rate: 16_000, freq: 440.0 });
        Request {
            tracks: [Some(src.clone()), Some(src)],
            start: 1.0,
            seconds: 2.0,
            out_rate: 48_000,
            which,
            edit: Edit::new(0.0),
            ratio: 0.96,
            mode,
            split: true,
        }
    }

    #[test]
    fn resample_changes_pitch_and_time_stretch_keeps_it() {
        let left = |f: &[[f32; 2]]| f.iter().map(|x| x[0]).collect::<Vec<_>>();
        let right = |f: &[[f32; 2]]| f.iter().map(|x| x[1]).collect::<Vec<_>>();
        let out = render(&request(StretchMode::Resample, Which::Both));
        assert_eq!(out.len(), 96_000);
        assert!((freq(&left(&out), 48_000) - 440.0).abs() < 2.0);
        assert!((freq(&right(&out), 48_000) - 440.0 * 0.96).abs() < 2.0);
        let out = render(&request(StretchMode::TimeStretch, Which::Second));
        let r = right(&out);
        assert!((freq(&r, 48_000) - 440.0).abs() < 4.0, "{}", freq(&r, 48_000));
        let rms = (r.iter().map(|s| s * s).sum::<f32>() / r.len() as f32).sqrt();
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.05, "{rms}");
    }

    #[test]
    fn second_track_plays_the_original_in_a_gap_filled_from_it() {
        // Gap from 1.5 s to 2.0 s filled from the original (a 440 Hz sine), the second track is silent.
        struct Silent;
        impl SampleSource for Silent {
            fn id(&self) -> u64 {
                2
            }
            fn rate(&self) -> u32 {
                16_000
            }
            fn len(&self) -> Option<i64> {
                Some(16_000 * 60)
            }
            fn read(&self, _start: i64, out: &mut [f32], _wait: bool) -> bool {
                out.fill(0.0);
                true
            }
            fn version(&self) -> u64 {
                0
            }
        }
        let mut req = request(StretchMode::Untouched, Which::Second);
        req.tracks[1] = Some(Arc::new(Silent));
        let fill = GapFill { mode: GapMode::Original, crossfade: 0.1, ..GapFill::default() };
        req.edit = Edit { cuts: vec![1.5], offsets: vec![0.0, -0.5], gaps: vec![fill], original_fx: Default::default() };
        let out = render(&req);
        let rms = |a: usize, b: usize| (out[a..b].iter().map(|s| s[1] * s[1]).sum::<f32>() / (b - a) as f32).sqrt();
        assert!(rms(0, 18_000) < 1e-6, "before the fill");
        assert!(rms(26_000, 46_000) > 0.3, "in the fill");
        assert!(rms(54_000, 90_000) < 1e-6, "after the fill");
    }

    #[test]
    fn second_track_is_silent_in_a_gap() {
        // The second track is cut at 1.5 s and the right part starts 0.5 s later: a gap from 1.5 s to 2.0 s.
        let mut req = request(StretchMode::Untouched, Which::Second);
        req.edit = Edit { cuts: vec![1.5], offsets: vec![0.0, -0.5], gaps: vec![GapFill::default()], original_fx: Default::default() };
        let out = render(&req);
        let rms = |a: usize, b: usize| (out[a..b].iter().map(|s| s[1] * s[1]).sum::<f32>() / (b - a) as f32).sqrt();
        assert!(rms(0, 20_000) > 0.3, "before the gap");
        assert!(rms(26_000, 46_000) < 1e-6, "in the gap");
        assert!(rms(52_000, 90_000) > 0.3, "after the gap");
    }
}
