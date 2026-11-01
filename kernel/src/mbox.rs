//! Mailboxes, as Zephyr's: find one by its devicetree label, and send on channels.

use hermes_drivers::mbox::MboxRef;
pub use hermes_kcore::mbox::{Mbox, MboxError, property};

/// The mailbox with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<MboxRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<MboxRef>().copied())?
}
