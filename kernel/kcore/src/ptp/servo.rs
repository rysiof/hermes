//! A PI servo, as linuxptp's `pi.c` is: a first estimate of the frequency and one step, then proportional
//! and integral terms on each offset. Its output is the clock's frequency offset in parts per billion, which
//! the clock's rate is set to the negative of, as linuxptp does.
//!
//! Where linuxptp estimates from the first sample and the one at the end of the wait, this fits a line to
//! every sample in between, by least squares, and steps by where the line is at the end rather than by the
//! last sample. With two samples that's the same thing; with software timestamps on QEMU, where one sample
//! can be hundreds of microseconds out, it's the difference between starting tens of ppm wrong and a few.

/// What to do with the clock after a sample.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ServoState {
    /// Nothing yet.
    Unlocked,
    /// Step the clock by the negative of the offset, and set its frequency.
    Jump,
    /// Set its frequency.
    Locked,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ServoConfig {
    /// linuxptp's `pi_proportional_scale` and `pi_integral_scale`, for a one second interval, and what
    /// each is raised to the interval's power by.
    pub kp_scale: f64,
    pub ki_scale: f64,
    pub kp_exponent: f64,
    pub ki_exponent: f64,
    /// The terms are held to these over the interval.
    pub kp_norm_max: f64,
    pub ki_norm_max: f64,
    /// The first time it locks, an offset larger than this, in nanoseconds, is stepped: `first_step_threshold`.
    pub first_step_threshold: i64,
    /// Afterwards, an offset larger than this starts again from the beginning, if it isn't zero.
    pub step_threshold: i64,
    /// The most frequency offset that can be asked for, in parts per billion.
    pub max_frequency: f64,
}

impl ServoConfig {
    /// linuxptp's defaults for hardware timestamps, which it takes for anything not told otherwise.
    pub const DEFAULT: Self = Self {
        kp_scale: 0.7,
        ki_scale: 0.3,
        kp_exponent: -0.3,
        ki_exponent: 0.4,
        kp_norm_max: 0.7,
        ki_norm_max: 0.3,
        first_step_threshold: 20_000,
        step_threshold: 0,
        max_frequency: 500_000.0,
    };

    /// linuxptp's for software timestamps, which are noisier: smaller terms, and a longer first estimate.
    pub const SOFTWARE: Self = Self {
        kp_scale: 0.1,
        ki_scale: 0.001,
        ..Self::DEFAULT
    };
}

/// linuxptp's margin on the first interval.
const FREQ_EST_MARGIN: f64 = 0.001;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PiServo {
    config: ServoConfig,
    kp: f64,
    ki: f64,
    fit: Fit,
    count: u8,
    drift: f64,
    last_freq: f64,
    first_update: bool,
}

/// A line fitted to offsets against local time, from the first sample, which both are counted from so
/// that a first offset of years loses no precision.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct Fit {
    local0: i64,
    offset0: i64,
    last_x: f64,
    n: f64,
    sx: f64,
    sy: f64,
    sxx: f64,
    sxy: f64,
}

impl Fit {
    fn start(offset: i64, local: i64) -> Self {
        let mut fit = Self {
            local0: local,
            offset0: offset,
            ..Self::default()
        };
        fit.add(offset, local);
        fit
    }

    fn add(&mut self, offset: i64, local: i64) {
        let x = local.wrapping_sub(self.local0) as f64;
        let y = offset.wrapping_sub(self.offset0) as f64;
        self.last_x = x;
        self.n += 1.0;
        self.sx += x;
        self.sy += y;
        self.sxx += x * x;
        self.sxy += x * y;
    }

    /// Nanoseconds of offset per nanosecond, and where the line is at the last sample.
    fn line(&self) -> (f64, i64) {
        let spread = self.n * self.sxx - self.sx * self.sx;
        let slope = if spread > 0.0 {
            (self.n * self.sxy - self.sx * self.sy) / spread
        } else {
            0.0
        };
        let intercept = (self.sy - slope * self.sx) / self.n;
        (
            slope,
            self.offset0.saturating_add((intercept + slope * self.last_x) as i64),
        )
    }
}

/// `base ^ exponent` for a positive base, which `core` has no `powf` for: by `exp(exponent * ln(base))`
/// with series that are good to far better than a servo needs over the intervals PTP has, 2^-7 to 2^7.
fn powf(base: f64, exponent: f64) -> f64 {
    exp(exponent * ln(base))
}

fn ln(x: f64) -> f64 {
    // x = m * 2^k with m in [1, 2), then ln m = 2 atanh((m - 1) / (m + 1)).
    let mut m = x;
    let mut k = 0;
    while m >= 2.0 {
        m /= 2.0;
        k += 1;
    }
    while m < 1.0 {
        m *= 2.0;
        k -= 1;
    }
    let y = (m - 1.0) / (m + 1.0);
    let (mut term, mut sum, y2) = (y, 0.0, y * y);
    for n in 0..20 {
        sum += term / f64::from(2 * n + 1);
        term *= y2;
    }
    2.0 * sum + f64::from(k) * core::f64::consts::LN_2
}

fn exp(x: f64) -> f64 {
    // e^x = (e^(x / 2^8))^(2^8), with the small one by its series.
    let small = x / 256.0;
    let (mut term, mut sum) = (1.0, 1.0);
    for n in 1..16 {
        term *= small / f64::from(n);
        sum += term;
    }
    for _ in 0..8 {
        sum *= sum;
    }
    sum
}

impl PiServo {
    /// `frequency` is the clock's frequency offset now, as the servo's output would say it: the negative of
    /// its rate.
    pub fn new(config: ServoConfig, frequency: f64) -> Self {
        let mut servo = Self {
            config,
            kp: 0.0,
            ki: 0.0,
            fit: Fit::default(),
            count: 0,
            drift: frequency,
            last_freq: frequency,
            first_update: true,
        };
        servo.set_interval(1.0);
        servo
    }

    /// The interval between samples, in seconds, which the terms are scaled by.
    pub fn set_interval(&mut self, interval: f64) {
        let c = &self.config;
        self.kp = (c.kp_scale * powf(interval, c.kp_exponent)).min(c.kp_norm_max / interval);
        self.ki = (c.ki_scale * powf(interval, c.ki_exponent)).min(c.ki_norm_max / interval);
    }

    pub fn terms(&self) -> (f64, f64) {
        (self.kp, self.ki)
    }

    /// Starts again from the frequency it's at.
    pub fn reset(&mut self) {
        self.count = 0;
    }

    /// Its estimate of the clock's frequency offset, without the proportional term: what a clock that's lost
    /// its master should hold to.
    pub fn drift(&self) -> f64 {
        self.drift
    }

    /// What to step the clock by the negative of, after a [`ServoState::Jump`]: the fitted offset at the last
    /// sample.
    pub fn jump_offset(&self) -> i64 {
        self.fit.line().1
    }

    /// Takes an offset from the master, in nanoseconds, measured at a local time, also in nanoseconds,
    /// and says what the frequency should now be and what else to do.
    pub fn sample(&mut self, offset: i64, local: i64) -> (f64, ServoState) {
        let mut ppb = self.last_freq;
        let max = self.config.max_frequency;
        let state = match self.count {
            0 => {
                self.fit = Fit::start(offset, local);
                self.count = 1;
                ServoState::Unlocked
            }
            1 => {
                if local <= self.fit.local0 {
                    self.count = 0;
                    ServoState::Unlocked
                } else {
                    self.fit.add(offset, local);
                    let elapsed = (local - self.fit.local0) as f64;
                    let seconds = elapsed / 1e9 * (1.0 + FREQ_EST_MARGIN);
                    let wait = (0.016 / self.ki).min(1000.0);
                    if seconds < wait {
                        ServoState::Unlocked
                    } else {
                        let (slope, fitted) = self.fit.line();
                        self.drift += (1e9 - self.drift) * slope;
                        self.drift = self.drift.clamp(-max, max);
                        let threshold = |limit: i64| limit != 0 && fitted.unsigned_abs() > limit.unsigned_abs();
                        let state = if (self.first_update && threshold(self.config.first_step_threshold))
                            || threshold(self.config.step_threshold)
                        {
                            ServoState::Jump
                        } else {
                            ServoState::Locked
                        };
                        self.first_update = false;
                        ppb = self.drift;
                        self.count = 2;
                        state
                    }
                }
            }
            _ => {
                let step = self.config.step_threshold;
                if step != 0 && offset.unsigned_abs() > step.unsigned_abs() {
                    self.count = 0;
                    ServoState::Unlocked
                } else {
                    let ki_term = self.ki * offset as f64;
                    ppb = self.kp * offset as f64 + self.drift + ki_term;
                    if ppb < -max {
                        ppb = -max;
                    } else if ppb > max {
                        ppb = max;
                    } else {
                        self.drift += ki_term;
                    }
                    ServoState::Locked
                }
            }
        };
        self.last_freq = ppb;
        (ppb, state)
    }
}
