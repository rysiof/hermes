//! Fuel gauges, as Zephyr's: find one by its devicetree label.

use hermes_drivers::fuel_gauge::GaugeRef;
pub use hermes_kcore::fuel_gauge::{BatteryError, FuelGauge, GaugeProperty};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<GaugeRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<GaugeRef>().copied())?
}
