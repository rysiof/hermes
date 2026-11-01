//! PWM, as Zephyr's: find a controller by its devicetree label, and say what each channel's to do.

use hermes_drivers::pwm::PwmRef;
pub use hermes_kcore::pwm::{Polarity, Pwm, PwmError};

/// The controller with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<PwmRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<PwmRef>().copied())?
}
