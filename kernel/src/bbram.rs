//! Battery-backed RAM, as Zephyr's: find it by its devicetree label.

use hermes_drivers::bbram::BbramRef;
pub use hermes_kcore::bbram::{Bbram, BbramError};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<BbramRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<BbramRef>().copied())?
}
