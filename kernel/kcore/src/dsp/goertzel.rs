//! Goertzel's algorithm: the power at one frequency over a block, for less than an FFT costs when only a
//! few frequencies matter, as for tones and DTMF. `s[n] = x[n] + 2cos(ω)·s[n-1] - s[n-2]`, and at the end
//! `|X|² = s₁² + s₂² - 2cos(ω)·s₁·s₂`, which for ω = 2πk/N is the DFT's bin k. ω needn't be a bin's.
//!
//! The fixed-point one keeps `s` as an integer in the samples' units, in an `i64`, with the coefficient in
//! Q30, and rounds each product: after N samples `s` is within N·N/2 steps of exact, against values that
//! grow to N times the amplitude, so the power's relative error is below N/amplitude, a few in ten thousand
//! for a block of 256 at a tenth of full scale. Its power is `|X|²` in squared sample units, unscaled. Blocks
//! of up to 8192 samples, which keeps the products inside an `i64` at full scale.

use super::math::{TAU, cos};

/// `2cos(ω)` for a frequency at a rate.
const fn coefficient(rate: f64, frequency: f64) -> f64 {
    2.0 * cos(TAU * frequency / rate)
}

pub struct GoertzelQ15 {
    /// 2cos(ω) in Q30.
    coefficient: i64,
    s1: i64,
    s2: i64,
    count: u32,
}

impl GoertzelQ15 {
    pub const fn new(rate: f64, frequency: f64) -> Self {
        let c = coefficient(rate, frequency) * (1u64 << 30) as f64;
        Self {
            coefficient: if c >= 0.0 {
                (c + 0.5) as i64
            } else {
                -((-c + 0.5) as i64)
            },
            s1: 0,
            s2: 0,
            count: 0,
        }
    }

    pub fn reset(&mut self) {
        (self.s1, self.s2, self.count) = (0, 0, 0);
    }

    pub fn push(&mut self, samples: &[i16]) {
        for &x in samples {
            let feedback = (self.coefficient * self.s1 + (1 << 29)) >> 30;
            let s = i64::from(x) + feedback - self.s2;
            (self.s2, self.s1) = (self.s1, s);
        }
        self.count += samples.len() as u32;
    }

    /// |X|² over what's been pushed since the start or `reset`.
    pub fn power(&self) -> u128 {
        let (s1, s2) = (i128::from(self.s1), i128::from(self.s2));
        let cross = (i128::from(self.coefficient) * s1 * s2) >> 30;
        (s1 * s1 + s2 * s2 - cross).max(0) as u128
    }

    /// The power as a fraction of what a full-scale sine at exactly this frequency would have over as many
    /// samples, (N/2 · 32768)², in Q15. A sine of amplitude A comes out as about (A/32768)².
    pub fn relative_power(&self) -> u32 {
        let n = u128::from(self.count.max(1));
        let full = (n * 32768 / 2) * (n * 32768 / 2);
        ((self.power() << 15) / full).min(u128::from(u32::MAX)) as u32
    }

    pub fn count(&self) -> u32 {
        self.count
    }
}

pub struct GoertzelF32 {
    coefficient: f32,
    s1: f32,
    s2: f32,
}

impl GoertzelF32 {
    pub const fn new(rate: f64, frequency: f64) -> Self {
        Self {
            coefficient: coefficient(rate, frequency) as f32,
            s1: 0.0,
            s2: 0.0,
        }
    }

    pub fn reset(&mut self) {
        (self.s1, self.s2) = (0.0, 0.0);
    }

    pub fn push(&mut self, samples: &[f32]) {
        for &x in samples {
            let s = x + self.coefficient * self.s1 - self.s2;
            (self.s2, self.s1) = (self.s1, s);
        }
    }

    pub fn power(&self) -> f32 {
        self.s1 * self.s1 + self.s2 * self.s2 - self.coefficient * self.s1 * self.s2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn tone(frequency: f64, amplitude: f64, n: usize) -> Vec<i16> {
        (0..n)
            .map(|i| (amplitude * (core::f64::consts::TAU * frequency * i as f64 / 8000.0).sin()).round() as i16)
            .collect()
    }

    /// |DFT|² at bin k, by the definition in f64.
    fn bin_power(x: &[i16], k: f64) -> f64 {
        let (re, im) = x.iter().enumerate().fold((0.0, 0.0), |(re, im), (n, &v)| {
            let w = -core::f64::consts::TAU * k * n as f64 / x.len() as f64;
            (re + f64::from(v) * w.cos(), im + f64::from(v) * w.sin())
        });
        re * re + im * im
    }

    #[test]
    fn at_a_bin_it_is_the_dfts_power_within_its_bound() {
        // 8 kHz and 205 samples, as DTMF detectors use: 770 Hz is bin 19.7, and Goertzel needn't be on a bin.
        let x = tone(770.0, 3276.8, 205);
        let mut g = GoertzelQ15::new(8000.0, 770.0);
        g.push(&x);
        let exact = bin_power(&x, 770.0 * 205.0 / 8000.0);
        let ours = g.power() as f64;
        // N / amplitude = 205 / 3277 = 6%, as the bound in the description; it's far better in practice.
        assert!((ours - exact).abs() / exact < 205.0 / 3276.8, "{ours} {exact}");
        assert!((ours - exact).abs() / exact < 1e-4, "{ours} {exact}");
        let mut f = GoertzelF32::new(8000.0, 770.0);
        f.push(&x.iter().map(|&v| f32::from(v)).collect::<Vec<_>>());
        assert!((f64::from(f.power()) - exact).abs() / exact < 1e-4);
    }

    #[test]
    fn a_tone_shows_at_its_own_frequency_and_not_at_its_neighbours() {
        // DTMF's 1: 697 and 1209 Hz together.
        let x: Vec<i16> = tone(697.0, 8000.0, 205)
            .iter()
            .zip(tone(1209.0, 8000.0, 205))
            .map(|(a, b)| a + b)
            .collect();
        let power = |f: f64| {
            let mut g = GoertzelQ15::new(8000.0, f);
            g.push(&x);
            g.relative_power()
        };
        // (8000/32768)² in Q15 is about 1953.
        for there in [697.0, 1209.0] {
            assert!((1700..2100).contains(&power(there)), "{there}: {}", power(there));
        }
        for not in [770.0, 852.0, 941.0, 1336.0, 1477.0] {
            assert!(power(not) < 100, "{not}: {}", power(not));
        }
    }

    #[test]
    fn full_scale_for_a_long_block_can_not_overflow() {
        let x = tone(1000.0, 32767.0, 4096);
        let mut g = GoertzelQ15::new(8000.0, 1000.0);
        g.push(&x);
        assert!(
            (31_000..=33_000).contains(&g.relative_power()),
            "{}",
            g.relative_power()
        );
        g.reset();
        assert_eq!(g.power(), 0);
    }
}
