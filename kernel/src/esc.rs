//! ESCs on a PWM controller's channels, for the protocols that are a pulse's width: OneShot125, OneShot42,
//! Multishot and servo PWM. Their timings are `hermes_kcore::esc::analog`'s.
//!
//! DShot needs a timer with DMA to its compares, which no board here has a driver for, so it's only
//! `hermes_kcore::esc::dshot`: frames and the DMA buffers for them, and the answers back, for a driver to come.
//!
//! ```ignore
//! let motors = AnalogEsc::new(hermes::pwm::get("pwm0")?, [0, 1, 2, 3], Timing::new(Protocol::OneShot125, 2000)?);
//! motors.stop()?;               // the shortest pulse, which an ESC arms on
//! motors.set_all(&[150; 4])?;   // 15% each
//! ```

use hermes_drivers::pwm::PwmRef;
pub use hermes_kcore::esc::analog::{AnalogError, FULL, Protocol, Timing};
pub use hermes_kcore::esc::dshot;
use hermes_kcore::pwm::{Polarity, PwmError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EscError {
    Analog(AnalogError),
    Pwm(PwmError),
    /// There's no motor of that number.
    Motor,
}

impl From<AnalogError> for EscError {
    fn from(error: AnalogError) -> Self {
        EscError::Analog(error)
    }
}

impl From<PwmError> for EscError {
    fn from(error: PwmError) -> Self {
        EscError::Pwm(error)
    }
}

/// `N` motors, each on a channel of one controller, all at one protocol and rate.
pub struct AnalogEsc<const N: usize> {
    pwm: PwmRef,
    channels: [u8; N],
    timing: Timing,
}

impl<const N: usize> AnalogEsc<N> {
    pub const fn new(pwm: PwmRef, channels: [u8; N], timing: Timing) -> Self {
        Self { pwm, channels, timing }
    }

    pub const fn timing(&self) -> &Timing {
        &self.timing
    }

    /// Motor `motor` at `throttle` tenths of a percent.
    pub fn set(&self, motor: usize, throttle: u16) -> Result<(), EscError> {
        let channel = *self.channels.get(motor).ok_or(EscError::Motor)?;
        let pulse = self.timing.pulse_ns(throttle)?;
        self.pwm
            .set_nanoseconds(channel, self.timing.period_ns(), pulse, Polarity::Normal)?;
        Ok(())
    }

    pub fn set_all(&self, throttles: &[u16; N]) -> Result<(), EscError> {
        // Every throttle's checked before any's changed, so that a bad one leaves them all as they were.
        for throttle in throttles {
            self.timing.pulse_ns(*throttle)?;
        }
        for (motor, throttle) in throttles.iter().enumerate() {
            self.set(motor, *throttle)?;
        }
        Ok(())
    }

    /// No throttle on any: the shortest pulse, which is what an ESC wants to see to arm.
    pub fn stop(&self) -> Result<(), EscError> {
        self.set_all(&[0; N])
    }

    /// No pulses at all, as for a controller that's lost its outputs: an ESC stops when its signal goes.
    pub fn off(&self) -> Result<(), EscError> {
        for channel in self.channels {
            self.pwm.set_cycles(channel, 0, 0, Polarity::Normal)?;
        }
        Ok(())
    }
}
