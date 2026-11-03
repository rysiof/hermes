//! Gain, mixing and changing the sample rate, on Q15 samples.
//!
//! A mix is added up exactly, in an `i32`, and saturated once at the end, so two loud inputs that cancel
//! each other come out as what's left rather than clipped along the way.
//!
//! The rate converter interpolates linearly, at a step in Q16.16: cheap, and good enough for speech and
//! for tones well below the Nyquist frequency. Its error on a sine of amplitude A at ω radians a sample is
//! at most A·ω²/8, plus half a step of rounding: 0.05% of A for 440 Hz at 44.1 kHz. There's no filter in
//! front of it, so going down in rate aliases whatever's above the new Nyquist frequency: filter first,
//! with [`super::fir`], for that.

use super::fixed::{Q15, sat16};

/// Each sample scaled by `gain`, rounded and saturated.
pub fn apply_gain(samples: &mut [i16], gain: Q15) {
    for x in samples {
        *x = gain.scale(*x);
    }
}

/// A gain in decibels, at most 0, as Q15. Below about -90 dB it's 0.
pub const fn gain_from_db(db: f64) -> Q15 {
    Q15::from_f64(super::math::db_to_gain(if db > 0.0 { 0.0 } else { db }))
}

/// Mixes `INPUTS` streams, each with its own gain.
pub struct Mixer<const INPUTS: usize> {
    gains: [i16; INPUTS],
}

impl<const INPUTS: usize> Mixer<INPUTS> {
    pub const fn new(gains: [Q15; INPUTS]) -> Self {
        let mut raw = [0; INPUTS];
        let mut i = 0;
        while i < INPUTS {
            raw[i] = gains[i].0;
            i += 1;
        }
        Self { gains: raw }
    }

    pub fn set_gain(&mut self, input: usize, gain: Q15) {
        self.gains[input] = gain.0;
    }

    /// `output[n]` is the sum of `inputs[i][n]` times their gains. Each input is as long as the output.
    pub fn mix(&self, inputs: [&[i16]; INPUTS], output: &mut [i16]) {
        for input in &inputs {
            assert_eq!(input.len(), output.len());
        }
        for (n, y) in output.iter_mut().enumerate() {
            let sum: i64 = inputs
                .iter()
                .zip(&self.gains)
                .map(|(input, &g)| i64::from(input[n]) * i64::from(g))
                .sum();
            *y = sat16(((sum + (1 << 14)) >> 15).clamp(i32::MIN as i64, i32::MAX as i64) as i32);
        }
    }
}

/// Makes stereo out of mono, the same on both sides.
pub fn mono_to_stereo(mono: &[i16], stereo: &mut [i16]) {
    assert_eq!(stereo.len(), mono.len() * 2);
    for (pair, &x) in stereo.as_chunks_mut::<2>().0.iter_mut().zip(mono) {
        pair[0] = x;
        pair[1] = x;
    }
}

/// From one rate to another by linear interpolation, on one channel.
pub struct Resampler {
    /// Input samples per output sample, in Q16.16.
    step: u64,
    /// Where the next output falls, in Q16.16, counted from `previous`.
    position: u64,
    previous: i16,
}

impl Resampler {
    pub const fn new(input_rate: u32, output_rate: u32) -> Self {
        assert!(input_rate > 0 && output_rate > 0);
        Self {
            step: ((input_rate as u64) << 16) / output_rate as u64,
            position: 0,
            previous: 0,
        }
    }

    /// The most `process` can make of this many input samples.
    pub const fn max_output(&self, input: usize) -> usize {
        ((input as u64) << 16).div_ceil(self.step) as usize + 1
    }

    /// Takes all of `input`, and returns how many samples it put at the start of `output`, which needs
    /// room for `max_output`.
    pub fn process(&mut self, input: &[i16], output: &mut [i16]) -> usize {
        assert!(output.len() >= self.max_output(input.len()));
        let mut produced = 0;
        let sample = |index: usize| if index == 0 { self.previous } else { input[index - 1] };
        loop {
            let whole = (self.position >> 16) as usize;
            if whole + 1 > input.len() {
                break;
            }
            let (a, b) = (i64::from(sample(whole)), i64::from(sample(whole + 1)));
            let fraction = (self.position & 0xffff) as i64;
            output[produced] = sat16((a + (((b - a) * fraction + (1 << 15)) >> 16)) as i32);
            produced += 1;
            self.position += self.step;
        }
        if let Some(&last) = input.last() {
            self.previous = last;
            self.position -= (input.len() as u64) << 16;
        }
        produced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn a_mix_saturates_once_at_the_end() {
        let mixer = Mixer::new([Q15::MAX, Q15::MAX, Q15(16384)]);
        let a = [30000, 30000, -30000, 100];
        let b = [30000, -30000, -30000, 100];
        let c = [-20000, 0, 0, 100];
        let mut out = [0; 4];
        mixer.mix([&a, &b, &c], &mut out);
        // 30000 + 30000 - 10000 is 50000 past saturating, which a sum saturating as it went would make 22767.
        assert_eq!(out, [32767, 0, -32768, 250]);
    }

    #[test]
    fn gains_in_decibels_are_as_defined() {
        assert_eq!(gain_from_db(0.0), Q15::MAX);
        assert_eq!(gain_from_db(6.0), Q15::MAX);
        assert_eq!(gain_from_db(-6.020_599_913_279_624), Q15(16384));
        assert_eq!(gain_from_db(-200.0), Q15(0));
        let mut x = [1000, -1000, 32767];
        apply_gain(&mut x, Q15(16384));
        assert_eq!(x, [500, -500, 16384]);
    }

    #[test]
    fn the_same_rate_is_the_same_signal_one_sample_late() {
        let mut r = Resampler::new(48_000, 48_000);
        let input: Vec<i16> = (0..100).map(|n| n * 100).collect();
        let mut out = vec![0; r.max_output(100)];
        let produced = r.process(&input, &mut out);
        assert_eq!(produced, 100);
        assert_eq!(out[0], 0);
        assert_eq!(&out[1..100], &input[..99]);
    }

    #[test]
    fn a_sine_converted_is_the_sine_at_the_new_rate_within_the_bound() {
        let (from, f, a) = (44_100.0, 440.0, 10_000.0);
        let input: Vec<i16> = (0..4410)
            .map(|n| (a * (core::f64::consts::TAU * f * f64::from(n) / from).sin()).round() as i16)
            .collect();
        let mut r = Resampler::new(44_100, 48_000);
        let mut out = Vec::new();
        // In uneven pieces, which mustn't change anything.
        for piece in input.chunks(37) {
            let mut buffer = vec![0; r.max_output(piece.len())];
            let produced = r.process(piece, &mut buffer);
            out.extend_from_slice(&buffer[..produced]);
        }
        // 4410 in at 44.1 kHz is 0.1 s, which is 4800 out, give or take one at the end.
        assert!((4799..=4801).contains(&out.len()), "{}", out.len());
        let step = (44_100u64 << 16) / 48_000;
        let w = core::f64::consts::TAU * f / from;
        let bound = a * w * w / 8.0 + 0.5 + a * 1e-4;
        for (m, &y) in out.iter().enumerate().skip(2) {
            // Output m is at input position m·step, counted from the sample before the first, which is 0 rather
            // than the sine, so the first two are left out.
            let t = (m as u64 * step) as f64 / 65536.0 - 1.0;
            let exact = a * (w * t).sin();
            assert!((f64::from(y) - exact).abs() <= bound, "at {m}: {y} {exact}");
        }
    }

    #[test]
    fn stereo_from_mono_is_both_sides() {
        let mut stereo = [0; 6];
        mono_to_stereo(&[1, -2, 3], &mut stereo);
        assert_eq!(stereo, [1, 1, -2, -2, 3, 3]);
    }
}
