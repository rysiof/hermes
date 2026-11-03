//! Finite impulse response filters: each output is the last `TAPS` inputs weighted by the coefficients,
//! newest first. The history goes round a buffer, so a sample costs `TAPS` multiplies and no moves.
//!
//! The fixed-point one adds up exactly, in an `i64`, and rounds once at the end, so an output is within
//! half a step of the exact sum of the products, unless that's past full scale, when it saturates.

use super::fixed::{Q15, round_shift, sat16};

pub struct FirQ15<const TAPS: usize> {
    coefficients: [i16; TAPS],
    history: [i16; TAPS],
    /// Where the next sample goes.
    at: usize,
}

impl<const TAPS: usize> FirQ15<TAPS> {
    const CHECK: () = assert!(TAPS > 0);

    pub const fn new(coefficients: [Q15; TAPS]) -> Self {
        let () = Self::CHECK;
        let mut raw = [0; TAPS];
        let mut i = 0;
        while i < TAPS {
            raw[i] = coefficients[i].0;
            i += 1;
        }
        Self {
            coefficients: raw,
            history: [0; TAPS],
            at: 0,
        }
    }

    pub fn reset(&mut self) {
        self.history = [0; TAPS];
        self.at = 0;
    }

    pub fn process_sample(&mut self, sample: i16) -> i16 {
        self.history[self.at] = sample;
        let mut sum: i64 = 0;
        // Coefficient 0 goes with the newest, which is at `at`, and so on backwards round the ring.
        let (recent, oldest) = self.history.split_at(self.at + 1);
        for (&x, &h) in recent.iter().rev().chain(oldest.iter().rev()).zip(&self.coefficients) {
            sum += i64::from(x) * i64::from(h);
        }
        self.at = (self.at + 1) % TAPS;
        sat16(round_shift(sum, 15).clamp(i32::MIN as i64, i32::MAX as i64) as i32)
    }

    /// Filters `input` into `output`, which must be as long.
    pub fn process(&mut self, input: &[i16], output: &mut [i16]) {
        assert_eq!(input.len(), output.len());
        for (x, y) in input.iter().zip(output) {
            *y = self.process_sample(*x);
        }
    }

    /// In place.
    pub fn process_in_place(&mut self, samples: &mut [i16]) {
        for x in samples {
            *x = self.process_sample(*x);
        }
    }
}

pub struct FirF32<const TAPS: usize> {
    coefficients: [f32; TAPS],
    history: [f32; TAPS],
    at: usize,
}

impl<const TAPS: usize> FirF32<TAPS> {
    const CHECK: () = assert!(TAPS > 0);

    pub const fn new(coefficients: [f32; TAPS]) -> Self {
        let () = Self::CHECK;
        Self {
            coefficients,
            history: [0.0; TAPS],
            at: 0,
        }
    }

    pub fn reset(&mut self) {
        self.history = [0.0; TAPS];
        self.at = 0;
    }

    pub fn process_sample(&mut self, sample: f32) -> f32 {
        self.history[self.at] = sample;
        let (recent, oldest) = self.history.split_at(self.at + 1);
        let sum = recent
            .iter()
            .rev()
            .chain(oldest.iter().rev())
            .zip(&self.coefficients)
            .map(|(x, h)| x * h)
            .sum();
        self.at = (self.at + 1) % TAPS;
        sum
    }

    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        assert_eq!(input.len(), output.len());
        for (x, y) in input.iter().zip(output) {
            *y = self.process_sample(*x);
        }
    }
}

/// A windowed-sinc low-pass of `TAPS` taps, cut off at `cutoff` as a fraction of the sample rate, below a
/// half. Hamming's window, and normalised to a gain of exactly 1 at DC before rounding to Q15.
pub const fn lowpass_q15<const TAPS: usize>(cutoff: f64) -> [Q15; TAPS] {
    let taps = lowpass_f64::<TAPS>(cutoff);
    let mut out = [Q15::ZERO; TAPS];
    let mut i = 0;
    while i < TAPS {
        out[i] = Q15::from_f64(taps[i]);
        i += 1;
    }
    out
}

pub const fn lowpass_f32<const TAPS: usize>(cutoff: f64) -> [f32; TAPS] {
    let taps = lowpass_f64::<TAPS>(cutoff);
    let mut out = [0.0; TAPS];
    let mut i = 0;
    while i < TAPS {
        out[i] = taps[i] as f32;
        i += 1;
    }
    out
}

const fn lowpass_f64<const TAPS: usize>(cutoff: f64) -> [f64; TAPS] {
    use super::math::{PI, cos, sin};
    let mut taps = [0.0; TAPS];
    let middle = (TAPS as f64 - 1.0) / 2.0;
    let mut sum = 0.0;
    let mut i = 0;
    while i < TAPS {
        let t = i as f64 - middle;
        let sinc = if t == 0.0 {
            2.0 * cutoff
        } else {
            sin(2.0 * PI * cutoff * t) / (PI * t)
        };
        let window = if TAPS == 1 {
            1.0
        } else {
            0.54 - 0.46 * cos(2.0 * PI * i as f64 / (TAPS as f64 - 1.0))
        };
        taps[i] = sinc * window;
        sum += taps[i];
        i += 1;
    }
    let mut i = 0;
    while i < TAPS {
        taps[i] /= sum;
        i += 1;
    }
    taps
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// From NumPy: `np.convolve(x, h)[:len(x)]` for these, in exact integers, then rounded as `round_shift` does,
    /// half up: `(sum + 16384) >> 15`.
    const H: [i16; 5] = [8192, -4096, 16384, 2048, -1024];
    const X: [i16; 12] = [1000, -2000, 3000, 32767, -32768, 0, 5, -5, 12345, -12345, 100, 7];
    const Y: [i16; 12] = [
        250, -625, 1500, 6879, -10944, 20730, -14429, -3074, 4113, -4632, 7740, -5412,
    ];

    #[test]
    fn integer_inputs_come_out_as_numpys_convolution_rounded() {
        let mut fir = FirQ15::new(H.map(Q15));
        let mut out = [0; 12];
        fir.process(&X, &mut out);
        assert_eq!(out, Y);
    }

    #[test]
    fn the_ring_comes_round_the_same_as_a_straight_convolution() {
        // A long input, so that the ring wraps many times, against the definition.
        let x: Vec<i16> = (0..500).map(|i: i32| ((i * 7919) % 65536 - 32768) as i16).collect();
        let mut fir = FirQ15::new(H.map(Q15));
        for (n, &sample) in x.iter().enumerate() {
            let exact: i64 = (0..H.len())
                .filter(|&k| k <= n)
                .map(|k| i64::from(H[k]) * i64::from(x[n - k]))
                .sum();
            let expected = ((exact + 16384) >> 15).clamp(-32768, 32767) as i16;
            assert_eq!(fir.process_sample(sample), expected, "at {n}");
        }
    }

    #[test]
    fn past_full_scale_it_saturates() {
        let mut fir = FirQ15::new([Q15::MAX; 4]);
        let out: Vec<i16> = [32767i16; 4].iter().map(|&x| fir.process_sample(x)).collect();
        assert_eq!(out, [32766, 32767, 32767, 32767]);
        let mut fir = FirQ15::new([Q15::MAX; 4]);
        assert_eq!(fir.process_sample(-32768), -32767);
        assert_eq!(fir.process_sample(-32768), -32768);
    }

    #[test]
    fn floating_point_agrees_with_fixed_to_within_its_rounding() {
        let h = lowpass_f32::<15>(0.1);
        let hq = lowpass_q15::<15>(0.1);
        let mut f = FirF32::new(h);
        let mut q = FirQ15::new(hq);
        for i in 0..300 {
            let x = ((i * 3301) % 20000 - 10000) as i16;
            let a = f.process_sample(f32::from(x) / 32768.0) * 32768.0;
            let b = f32::from(q.process_sample(x));
            // 15 coefficients each rounded by up to half a step, on inputs below a third of full scale, and the output's own half.
            assert!(
                (a - b).abs() <= 15.0 * 0.5 * 10000.0 / 32768.0 + 0.5 + 0.01,
                "{a} {b} at {i}"
            );
        }
    }

    #[test]
    fn a_designed_lowpass_passes_dc_and_stops_what_it_should() {
        let h = lowpass_f32::<31>(0.1);
        let dc: f32 = h.iter().sum();
        assert!((dc - 1.0).abs() < 1e-6);
        // Symmetric, so linear phase.
        for i in 0..31 {
            assert!((h[i] - h[30 - i]).abs() < 1e-7);
        }
        // Its response at 0.3 of the rate, well into the stop band, is below -40 dB.
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (n, &c) in h.iter().enumerate() {
            let w = 2.0 * core::f64::consts::PI * 0.3 * n as f64;
            re += f64::from(c) * w.cos();
            im -= f64::from(c) * w.sin();
        }
        assert!((re * re + im * im).sqrt() < 0.01);
    }
}
