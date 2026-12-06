//! Streaming integrated loudness (ITU-R BS.1770 / EBU R128) of a mono signal.

use std::f64::consts::PI;

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    x: [f64; 2],
    y: [f64; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 2]) -> Self {
        Self { b, a, x: [0.0; 2], y: [0.0; 2] }
    }

    fn process(&mut self, x0: f64) -> f64 {
        let y0 = self.b[0] * x0 + self.b[1] * self.x[0] + self.b[2] * self.x[1] - self.a[0] * self.y[0] - self.a[1] * self.y[1];
        self.x = [x0, self.x[0]];
        self.y = [y0, self.y[0]];
        y0
    }
}

/// K-weighting: high shelf followed by a high-pass, for sample rate `fs`.
fn k_weighting(fs: f64) -> [Biquad; 2] {
    let (g, f0, q) = (3.999843853973347f64, 1681.974450955533f64, 0.7071752369554196f64);
    let k = (PI * f0 / fs).tan();
    let vh = 10f64.powf(g / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad::new(
        [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0],
        [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
    );
    let (f0, q) = (38.13547087602444f64, 0.5003270373238773f64);
    let k = (PI * f0 / fs).tan();
    let d = 1.0 + k / q + k * k;
    let high_pass = Biquad::new([1.0, -2.0, 1.0], [2.0 * (k * k - 1.0) / d, (1.0 - k / q + k * k) / d]);
    [shelf, high_pass]
}

pub struct LoudnessMeter {
    filters: [Biquad; 2],
    /// Samples per 100 ms sub-block.
    sub_len: usize,
    in_sub: usize,
    sum: f64,
    /// Mean square of each complete 100 ms sub-block.
    subs: Vec<f64>,
}

impl LoudnessMeter {
    pub fn new(rate: u32) -> Self {
        let fs = rate as f64;
        Self { filters: k_weighting(fs), sub_len: ((fs * 0.1).round() as usize).max(1), in_sub: 0, sum: 0.0, subs: Vec::new() }
    }

    pub fn push(&mut self, samples: &[i16]) {
        for &s in samples {
            let mut v = s as f64 / 32768.0;
            for f in &mut self.filters {
                v = f.process(v);
            }
            self.sum += v * v;
            self.in_sub += 1;
            if self.in_sub == self.sub_len {
                self.subs.push(self.sum / self.sub_len as f64);
                self.sum = 0.0;
                self.in_sub = 0;
            }
        }
    }

    /// Integrated loudness in LUFS; `None` for silence or less than 400 ms of audio.
    pub fn integrated(&self) -> Option<f32> {
        let loudness = |z: f64| -0.691 + 10.0 * z.log10();
        let blocks: Vec<f64> = self.subs.windows(4).map(|w| w.iter().sum::<f64>() / 4.0).collect();
        let abs: Vec<f64> = blocks.iter().copied().filter(|z| loudness(*z) > -70.0).collect();
        if abs.is_empty() {
            return None;
        }
        let gate = loudness(abs.iter().sum::<f64>() / abs.len() as f64) - 10.0;
        let kept: Vec<f64> = abs.into_iter().filter(|z| loudness(*z) > gate).collect();
        if kept.is_empty() {
            return None;
        }
        Some(loudness(kept.iter().sum::<f64>() / kept.len() as f64) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, amp: f64, secs: u32) -> Vec<i16> {
        (0..rate * secs).map(|n| (amp * (2.0 * PI * 997.0 * n as f64 / rate as f64).sin()).round() as i16).collect()
    }

    fn measure(samples: &[i16], rate: u32) -> Option<f32> {
        let mut m = LoudnessMeter::new(rate);
        // Fed in uneven chunks, as the decoder does.
        for c in samples.chunks(1000) {
            m.push(c);
        }
        m.integrated()
    }

    #[test]
    fn full_scale_sine() {
        for rate in [48000, 16000] {
            let l = measure(&sine(rate, 32767.0, 10), rate).unwrap();
            println!("full scale {rate}: {l}");
            assert!((l - -3.01).abs() < 0.1, "{rate}: {l}");
        }
    }

    #[test]
    fn quiet_sine() {
        let l = measure(&sine(48000, 3276.7, 10), 48000).unwrap();
        println!("-20 dBFS: {l}");
        assert!((l - -23.01).abs() < 0.1, "{l}");
    }

    #[test]
    fn silence_and_short() {
        assert_eq!(measure(&vec![0i16; 48000 * 5], 48000), None);
        assert_eq!(measure(&sine(48000, 20000.0, 1)[..10000], 48000), None);
    }
}
