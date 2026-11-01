//! Chargers, as Zephyr's: find one by its devicetree label.

use hermes_drivers::charger::ChargerRef;
pub use hermes_kcore::fuel_gauge::{BatteryError, Charger};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<ChargerRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<ChargerRef>().copied())?
}
