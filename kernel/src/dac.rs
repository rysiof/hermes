//! DACs, as Zephyr's: find one by its devicetree label, set up a channel, and write it.

use hermes_drivers::dac::DacRef;
pub use hermes_kcore::dac::{Dac, DacError};

/// The DAC with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<DacRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<DacRef>().copied())?
}
