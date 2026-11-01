//! Reset controllers, as Zephyr's: find one by its devicetree label.

use hermes_drivers::reset::ResetRef;
pub use hermes_kcore::reset::{ResetController, ResetError};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<ResetRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<ResetRef>().copied())?
}
