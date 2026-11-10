//! Mailboxes, as Zephyr's: find one by its devicetree label, and send on channels.

pub use hermes_drivers::mbox::MboxRef;
pub use hermes_kcore::mbox::{Mbox, MboxCallback, MboxError, property};

/// The mailbox with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<MboxRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<MboxRef>().copied())?
}

/// As [`get`], the device's own reference, for keeping.
pub fn get_ref(name: &str) -> Option<&'static MboxRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<MboxRef>())?
}
