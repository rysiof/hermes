//! Regulators, as Zephyr's: find one by its devicetree label.

use hermes_drivers::regulator::RegulatorRef;
pub use hermes_kcore::regulator::{Regulator, RegulatorError};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<RegulatorRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<RegulatorRef>().copied())?
}
