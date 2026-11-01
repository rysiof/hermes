//! Blocks of shared registers, as Zephyr's `syscon`: find one by its devicetree label.

use hermes_drivers::syscon::SysconRef;
pub use hermes_kcore::syscon::{Syscon, SysconError};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<SysconRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<SysconRef>().copied())?
}
