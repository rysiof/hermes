//! Clock controllers, as Zephyr's: find one by its devicetree label, and turn clocks on and off.

use hermes_drivers::clock_control::ClockRef;
pub use hermes_kcore::clock_control::{ClockControl, ClockError, ClockStatus};

/// The clock controller with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<ClockRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<ClockRef>().copied())?
}
