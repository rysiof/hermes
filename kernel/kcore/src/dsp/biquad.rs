//! Second-order IIR sections, and cascades of them, designed by Robert Bristow-Johnson's cookbook.
//!
//! The fixed-point section is direct form I, with Q31 samples and Q30 coefficients, so that coefficients
//! up to ±2 fit, as a low-pass's `a1` comes close to. Each product is rounded to Q31 before the sum, in an
//! `i64`, so an output is within 2.5 steps of Q31 of what exact arithmetic on the same coefficients would
//! give, before the feedback carries it on. Direct form I keeps the state as inputs and outputs, which
//! can't overflow on their own, where direct form II's middle can. A section whose output goes past full
//! scale saturates there, and its state with it.
//!
//! The `f32` section is direct form II transposed, which is what floating point does best.

use super::fixed::{Q15, Q31, round_shift, sat32};
use super::math::{TAU, cos, db_to_gain, sin};

/// Normalised so that `a0` is 1, and with the feedback's sign as in the difference equation:
/// `y = b0·x + b1·x₁ + b2·x₂ - a1·y₁ - a2·y₂`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Coefficients {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl Coefficients {
    const fn normalised(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    /// The angle and the cookbook's α for a frequency and Q.
    const fn angle(rate: f64, frequency: f64, q: f64) -> (f64, f64, f64) {
        let w0 = TAU * frequency / rate;
        (cos(w0), sin(w0), sin(w0) / (2.0 * q))
    }

    pub const fn lowpass(rate: f64, frequency: f64, q: f64) -> Self {
        let (c, _, alpha) = Self::angle(rate, frequency, q);
        Self::normalised(
            (1.0 - c) / 2.0,
            1.0 - c,
            (1.0 - c) / 2.0,
            1.0 + alpha,
            -2.0 * c,
            1.0 - alpha,
        )
    }

    pub const fn highpass(rate: f64, frequency: f64, q: f64) -> Self {
        let (c, _, alpha) = Self::angle(rate, frequency, q);
        Self::normalised(
            (1.0 + c) / 2.0,
            -(1.0 + c),
            (1.0 + c) / 2.0,
            1.0 + alpha,
            -2.0 * c,
            1.0 - alpha,
        )
    }

    /// With a gain of 1 at its peak.
    pub const fn bandpass(rate: f64, frequency: f64, q: f64) -> Self {
        let (c, _, alpha) = Self::angle(rate, frequency, q);
        Self::normalised(alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    pub const fn notch(rate: f64, frequency: f64, q: f64) -> Self {
        let (c, _, alpha) = Self::angle(rate, frequency, q);
        Self::normalised(1.0, -2.0 * c, 1.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    /// A bell, `gain_db` up or down at `frequency`.
    pub const fn peaking(rate: f64, frequency: f64, q: f64, gain_db: f64) -> Self {
        let (c, _, alpha) = Self::angle(rate, frequency, q);
        let a = db_to_gain(gain_db / 2.0);
        Self::normalised(
            1.0 + alpha * a,
            -2.0 * c,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * c,
            1.0 - alpha / a,
        )
    }

    /// Passes everything as it is.
    pub const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };
}

/// A coefficient in Q30, saturating at the ends of [-2, 2).
const fn q30(x: f64) -> i32 {
    let scaled = x * (1u64 << 30) as f64;
    if scaled >= i32::MAX as f64 {
        i32::MAX
    } else if scaled <= i32::MIN as f64 {
        i32::MIN
    } else if scaled >= 0.0 {
        (scaled + 0.5) as i32
    } else {
        -((-scaled + 0.5) as i32)
    }
}

#[derive(Clone, Copy)]
pub struct BiquadQ31 {
    /// b0, b1, b2, a1, a2, in Q30.
    c: [i32; 5],
    x1: i32,
    x2: i32,
    y1: i32,
    y2: i32,
}

impl BiquadQ31 {
    pub const fn new(c: Coefficients) -> Self {
        Self {
            c: [q30(c.b0), q30(c.b1), q30(c.b2), q30(c.a1), q30(c.a2)],
            x1: 0,
            x2: 0,
            y1: 0,
            y2: 0,
        }
    }

    pub fn reset(&mut self) {
        (self.x1, self.x2, self.y1, self.y2) = (0, 0, 0, 0);
    }

    pub fn process_sample(&mut self, x: Q31) -> Q31 {
        let term = |c: i32, s: i32| round_shift(i64::from(c) * i64::from(s), 30);
        let [b0, b1, b2, a1, a2] = self.c;
        let sum = term(b0, x.0) + term(b1, self.x1) + term(b2, self.x2) - term(a1, self.y1) - term(a2, self.y2);
        let y = sat32(sum);
        (self.x2, self.x1) = (self.x1, x.0);
        (self.y2, self.y1) = (self.y1, y);
        Q31(y)
    }
}

/// `N` sections, one after another, on Q15 samples carried between them in Q31.
pub struct CascadeQ31<const N: usize> {
    stages: [BiquadQ31; N],
}

impl<const N: usize> CascadeQ31<N> {
    pub const fn new(sections: [Coefficients; N]) -> Self {
        let mut stages = [BiquadQ31::new(Coefficients::IDENTITY); N];
        let mut i = 0;
        while i < N {
            stages[i] = BiquadQ31::new(sections[i]);
            i += 1;
        }
        Self { stages }
    }

    pub fn reset(&mut self) {
        for stage in &mut self.stages {
            stage.reset();
        }
    }

    pub fn process_q31(&mut self, x: Q31) -> Q31 {
        self.stages.iter_mut().fold(x, |x, stage| stage.process_sample(x))
    }

    pub fn process_sample(&mut self, x: i16) -> i16 {
        self.process_q31(Q15(x).to_q31()).to_q15().0
    }

    pub fn process_in_place(&mut self, samples: &mut [i16]) {
        for x in samples {
            *x = self.process_sample(*x);
        }
    }
}

#[derive(Clone, Copy)]
pub struct BiquadF32 {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    s1: f32,
    s2: f32,
}

impl BiquadF32 {
    pub const fn new(c: Coefficients) -> Self {
        Self {
            b0: c.b0 as f32,
            b1: c.b1 as f32,
            b2: c.b2 as f32,
            a1: c.a1 as f32,
            a2: c.a2 as f32,
            s1: 0.0,
            s2: 0.0,
        }
    }

    pub fn reset(&mut self) {
        (self.s1, self.s2) = (0.0, 0.0);
    }

    pub fn process_sample(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.s1;
        self.s1 = self.b1 * x - self.a1 * y + self.s2;
        self.s2 = self.b2 * x - self.a2 * y;
        y
    }
}

pub struct CascadeF32<const N: usize> {
    stages: [BiquadF32; N],
}

impl<const N: usize> CascadeF32<N> {
    pub const fn new(sections: [Coefficients; N]) -> Self {
        let mut stages = [BiquadF32::new(Coefficients::IDENTITY); N];
        let mut i = 0;
        while i < N {
            stages[i] = BiquadF32::new(sections[i]);
            i += 1;
        }
        Self { stages }
    }

    pub fn process_sample(&mut self, x: f32) -> f32 {
        self.stages.iter_mut().fold(x, |x, stage| stage.process_sample(x))
    }

    pub fn process_in_place(&mut self, samples: &mut [f32]) {
        for x in samples {
            *x = self.process_sample(*x);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// By NumPy, with the cookbook's formulas: fs = 48 kHz, 1 kHz, Q = 1/√2, then 5 kHz, Q = 2, +6 dB.
    const LOWPASS: [f64; 5] = [
        0.003916126660547383,
        0.007832253321094766,
        0.003916126660547383,
        -1.815341082704568,
        0.8310055893467576,
    ];
    const PEAKING: [f64; 5] = [
        1.096802343137901,
        -1.4323785981836634,
        0.7086713662912997,
        -1.4323785981836634,
        0.8054737094292008,
    ];
    /// The low-pass's impulse response, the first eight, by the difference equation in NumPy's `f64`.
    const IMPULSE: [f64; 8] = [
        0.003916126660547383,
        0.014941358933061076,
        0.027785466219663317,
        0.038023745544844945,
        0.04593618967471608,
        0.05179190722375645,
        0.055846746561926695,
        0.058341528983385293,
    ];

    fn as_array(c: Coefficients) -> [f64; 5] {
        [c.b0, c.b1, c.b2, c.a1, c.a2]
    }

    #[test]
    fn designs_are_the_cookbooks_as_numpy_computes_them() {
        let ours = as_array(Coefficients::lowpass(
            48_000.0,
            1000.0,
            core::f64::consts::FRAC_1_SQRT_2,
        ));
        for (a, b) in ours.iter().zip(LOWPASS) {
            assert!((a - b).abs() < 1e-14, "{ours:?}");
        }
        let ours = as_array(Coefficients::peaking(48_000.0, 5000.0, 2.0, 6.0));
        for (a, b) in ours.iter().zip(PEAKING) {
            assert!((a - b).abs() < 1e-14, "{ours:?}");
        }
    }

    /// The same difference equation in `f64`, as the reference for both kinds.
    fn reference(c: Coefficients, x: &[f64]) -> Vec<f64> {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        x.iter()
            .map(|&x0| {
                let y = c.b0 * x0 + c.b1 * x1 + c.b2 * x2 - c.a1 * y1 - c.a2 * y2;
                (x2, x1, y2, y1) = (x1, x0, y1, y);
                y
            })
            .collect()
    }

    #[test]
    fn the_impulse_response_is_numpys() {
        let c = Coefficients::lowpass(48_000.0, 1000.0, core::f64::consts::FRAC_1_SQRT_2);
        let mut x = [0.0; 100];
        x[0] = 1.0;
        let y = reference(c, &x);
        for (a, b) in y.iter().zip(IMPULSE) {
            assert!((a - b).abs() < 1e-15);
        }
        // Half full scale, in Q31, comes out as half of that, to within the bound.
        let mut q = BiquadQ31::new(c);
        let mut f = BiquadF32::new(c);
        for (n, &exact) in y.iter().enumerate() {
            let input = if n == 0 { Q31(1 << 30) } else { Q31(0) };
            let ours = q.process_sample(input).to_f64() * 2.0;
            assert!((ours - exact).abs() < 2e-8, "Q31 at {n}: {ours} {exact}");
            let ours = f.process_sample(if n == 0 { 1.0 } else { 0.0 });
            assert!((f64::from(ours) - exact).abs() < 1e-6, "f32 at {n}");
        }
    }

    #[test]
    fn a_long_run_of_noise_stays_within_the_bound_of_exact() {
        let c = Coefficients::lowpass(48_000.0, 1000.0, core::f64::consts::FRAC_1_SQRT_2);
        let mut seed = 12345u32;
        let x: Vec<f64> = (0..4000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                f64::from((seed >> 16) as i16) / 32768.0 * 0.5
            })
            .collect();
        let exact = reference(c, &x);
        let mut q = BiquadQ31::new(c);
        let mut worst = 0.0f64;
        for (&input, &y) in x.iter().zip(&exact) {
            let ours = q.process_sample(Q31::from_f64(input)).to_f64();
            worst = worst.max((ours - y).abs());
        }
        // Q30 coefficients are 2⁻³¹ from the design's, and the feedback's gain, |1/A(z)| up to about 140 here,
        // carries rounding on: a millionth of full scale is under a 30th of a Q15 step.
        assert!(worst < 1e-6, "{worst}");
    }

    #[test]
    fn a_cascade_is_its_sections_one_after_another() {
        let a = Coefficients::lowpass(48_000.0, 4000.0, 0.54);
        let b = Coefficients::lowpass(48_000.0, 4000.0, 1.31);
        let mut cascade = CascadeQ31::new([a, b]);
        let (mut one, mut two) = (BiquadQ31::new(a), BiquadQ31::new(b));
        let mut f = CascadeF32::new([a, b]);
        for n in 0..500 {
            let x = (((n * 7717) % 30000) - 15000) as i16;
            let by_hand = two.process_sample(one.process_sample(Q15(x).to_q31())).to_q15().0;
            assert_eq!(cascade.process_sample(x), by_hand);
            let float = f.process_sample(f32::from(x) / 32768.0) * 32768.0;
            assert!((float - f32::from(by_hand)).abs() <= 1.5, "{float} {by_hand}");
        }
    }

    #[test]
    fn a_tone_in_the_pass_band_passes_and_one_in_the_stop_band_does_not() {
        let mut cascade = CascadeQ31::new([Coefficients::lowpass(48_000.0, 1000.0, 0.707); 2]);
        let peak = |cascade: &mut CascadeQ31<2>, frequency: f64| {
            cascade.reset();
            (0..4800)
                .map(|n| {
                    let x = (16000.0 * (TAU * frequency * f64::from(n) / 48_000.0).sin()) as i16;
                    cascade.process_sample(x)
                })
                .skip(2400)
                .map(|y| y.unsigned_abs())
                .max()
                .unwrap()
        };
        assert!((15_800..=16_100).contains(&peak(&mut cascade, 100.0)));
        // Fourth order: -24 dB an octave, so below 1/250 two and a half octaves up and more.
        assert!(peak(&mut cascade, 6000.0) < 64);
    }

    #[test]
    fn past_full_scale_it_saturates_rather_than_wrapping() {
        // +12 dB at DC, on full scale.
        let mut q = BiquadQ31::new(Coefficients {
            b0: 1.99,
            ..Coefficients::IDENTITY
        });
        assert_eq!(q.process_sample(Q31::MAX), Q31::MAX);
        assert_eq!(q.process_sample(Q31::MIN), Q31::MIN);
    }
}
