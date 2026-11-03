//! Tones, for a synthesiser and for testing what's downstream: an oscillator with a phase of 32 bits, so
//! that its frequency is exact to 1/2³² of the rate and it never drifts, and an envelope to start and stop
//! one without a click.
//!
//! A sine comes from a table of 1024 points, made by the compiler, interpolated linearly: it's within 1.5
//! steps of Q15 of a true sine at the same phase, which interpolation contributes a fifth of a step to.

use super::fixed::{Q15, sat16};
use super::math::{TAU, sin};

const TABLE_BITS: u32 = 10;
const TABLE: usize = 1 << TABLE_BITS;

/// One turn of a sine, and the first point again at the end, so that interpolating needs no wrap.
static SINE: [i16; TABLE + 1] = sine_table();

const fn sine_table() -> [i16; TABLE + 1] {
    let mut table = [0; TABLE + 1];
    let mut i = 0;
    while i <= TABLE {
        table[i] = Q15::from_f64(sin(TAU * i as f64 / TABLE as f64)).0;
        i += 1;
    }
    table
}

/// A sine at a phase, a turn being 2³².
pub fn sine(phase: u32) -> i16 {
    let index = (phase >> (32 - TABLE_BITS)) as usize;
    let fraction = i32::from((phase >> (32 - TABLE_BITS - 16)) as u16);
    let (a, b) = (i32::from(SINE[index]), i32::from(SINE[index + 1]));
    sat16(a + (((b - a) * fraction + (1 << 15)) >> 16))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Waveform {
    Sine,
    Square,
    /// Rising from -1 to 1 over a period.
    Sawtooth,
    Triangle,
}

pub struct Oscillator {
    phase: u32,
    step: u32,
    rate: u32,
    amplitude: Q15,
    waveform: Waveform,
}

impl Oscillator {
    pub const fn new(waveform: Waveform, rate: u32, frequency_hz: u32, amplitude: Q15) -> Self {
        Self {
            phase: 0,
            step: Self::step(rate, frequency_hz as u64 * 1000),
            rate,
            amplitude,
            waveform,
        }
    }

    const fn step(rate: u32, millihertz: u64) -> u32 {
        ((millihertz << 32) / (rate as u64 * 1000)) as u32
    }

    /// For a frequency that isn't a whole number of hertz, as a musical scale's aren't.
    pub fn set_frequency_millihertz(&mut self, millihertz: u64) {
        self.step = Self::step(self.rate, millihertz);
    }

    pub fn set_amplitude(&mut self, amplitude: Q15) {
        self.amplitude = amplitude;
    }

    pub fn set_waveform(&mut self, waveform: Waveform) {
        self.waveform = waveform;
    }

    pub fn phase(&self) -> u32 {
        self.phase
    }

    pub fn next_sample(&mut self) -> i16 {
        let raw = match self.waveform {
            Waveform::Sine => sine(self.phase),
            Waveform::Square => {
                if self.phase < 1 << 31 {
                    i16::MAX
                } else {
                    i16::MIN
                }
            }
            Waveform::Sawtooth => (self.phase >> 16) as u16 as i16 ^ i16::MIN,
            Waveform::Triangle => {
                // Up for the first half and down for the second, from -1 to 1 and back.
                let folded = if self.phase < 1 << 31 { self.phase } else { !self.phase };
                ((folded >> 15) as i32 - 32768).clamp(-32768, 32767) as i16
            }
        };
        self.phase = self.phase.wrapping_add(self.step);
        self.amplitude.scale(raw)
    }

    pub fn fill(&mut self, out: &mut [i16]) {
        for x in out {
            *x = self.next_sample();
        }
    }
}

/// An envelope of attack, hold and release, linear, in samples: what keeps a tone from clicking on and off.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Envelope {
    attack: u32,
    release: u32,
    /// Samples since the note started, and how long it's held for before its release.
    at: u32,
    hold: u32,
}

impl Envelope {
    pub const fn new(attack: u32, hold: u32, release: u32) -> Self {
        Self {
            attack,
            release,
            at: 0,
            hold,
        }
    }

    /// The whole note, attack to the end of its release.
    pub const fn length(&self) -> u32 {
        self.attack + self.hold + self.release
    }

    pub fn finished(&self) -> bool {
        self.at >= self.length()
    }

    /// The gain for the next sample.
    pub fn next_gain(&mut self) -> Q15 {
        let at = self.at;
        self.at = self.at.saturating_add(1);
        let ramp = |n: u32, of: u32| Q15(((u64::from(n) * 32767) / u64::from(of.max(1))) as i16);
        if at < self.attack {
            ramp(at, self.attack)
        } else if at < self.attack + self.hold {
            Q15::MAX
        } else if at < self.length() {
            ramp(self.length() - at, self.release)
        } else {
            Q15::ZERO
        }
    }

    /// Scales samples by the envelope as it goes.
    pub fn apply(&mut self, samples: &mut [i16]) {
        for x in samples {
            *x = self.next_gain().scale(*x);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn a_sine_is_within_its_bound_of_a_true_one() {
        let mut worst = 0.0f64;
        for i in 0..100_000u32 {
            let phase = i.wrapping_mul(2_654_435_761);
            let exact = 32768.0 * (core::f64::consts::TAU * f64::from(phase) / 4_294_967_296.0).sin();
            worst = worst.max((f64::from(sine(phase)) - exact.clamp(-32768.0, 32767.0)).abs());
        }
        assert!(worst <= 1.5, "{worst}");
    }

    #[test]
    fn a_frequency_is_exact_over_a_second() {
        // 440 Hz at 48 kHz: after 48000 samples, 440 whole turns, to within a few steps of the phase.
        let mut osc = Oscillator::new(Waveform::Sine, 48_000, 440, Q15::MAX);
        for _ in 0..48_000 {
            osc.next_sample();
        }
        let error = osc.phase().min(osc.phase().wrapping_neg());
        assert!(error < 48_000, "{error}");
        // A note of the scale: A4 up a semitone is 466.164 Hz.
        osc.set_frequency_millihertz(466_164);
        let crossings = (0..48_000)
            .map(|_| osc.next_sample())
            .collect::<Vec<_>>()
            .windows(2)
            .filter(|w| w[0] < 0 && w[1] >= 0)
            .count();
        assert!((465..=467).contains(&crossings));
    }

    #[test]
    fn the_other_shapes_are_what_they_say() {
        let mut square = Oscillator::new(Waveform::Square, 8, 1, Q15::MAX);
        let samples: Vec<i16> = (0..8).map(|_| square.next_sample()).collect();
        assert_eq!(samples, [32766, 32766, 32766, 32766, -32767, -32767, -32767, -32767]);
        let mut saw = Oscillator::new(Waveform::Sawtooth, 4, 1, Q15::MAX);
        let samples: Vec<i16> = (0..4).map(|_| saw.next_sample()).collect();
        assert_eq!(samples, [-32767, -16383, 0, 16384]);
        let mut triangle = Oscillator::new(Waveform::Triangle, 4, 1, Q15::MAX);
        let samples: Vec<i16> = (0..4).map(|_| triangle.next_sample()).collect();
        assert_eq!(samples, [-32767, 0, 32766, -1]);
    }

    #[test]
    fn an_envelope_ramps_up_holds_and_ramps_down_to_nothing() {
        let mut envelope = Envelope::new(4, 2, 4);
        let gains: Vec<i16> = (0..12).map(|_| envelope.next_gain().0).collect();
        assert_eq!(
            gains,
            [0, 8191, 16383, 24575, 32767, 32767, 32767, 24575, 16383, 8191, 0, 0]
        );
        assert!(envelope.finished());
        assert_eq!(envelope.length(), 10);
    }
}
