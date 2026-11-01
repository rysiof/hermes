//! LEDs, as Zephyr's: find one by its devicetree label.

use hermes_drivers::led::LedRef;
pub use hermes_drivers::led::{Led, LedError};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<LedRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<LedRef>().copied())?
}
