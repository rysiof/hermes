//! Displays, as Zephyr's: find one by its devicetree label, and write rectangles of pixels to it.

use hermes_drivers::display::DisplayRef;
pub use hermes_kcore::display::{Capabilities, Display, DisplayError, PixelFormat, Rect};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<DisplayRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<DisplayRef>().copied())?
}
