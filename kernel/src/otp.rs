//! One-time programmable memory, as Zephyr's: find it by its devicetree label.

use hermes_drivers::otp::OtpRef;
pub use hermes_kcore::otp::{Otp, OtpError};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<OtpRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<OtpRef>().copied())?
}
