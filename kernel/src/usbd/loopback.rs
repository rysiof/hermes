//! The loopback function, `USBD_LOOPBACK_CLASS`, as Zephyr's: a vendor-specific interface whose bulk and
//! interrupt OUT endpoints' data comes back from their IN endpoints, and vendor requests 0x5b and 0x5c to the
//! device, for Linux's `usbtest` and `testusb`. It needs nothing of the application but to be enabled.

use super::lock;
pub use hermes_kcore::usbd::loopback::Counts;

pub(crate) type Class = hermes_kcore::usbd::loopback::Loopback<1024>;

/// What's been looped so far.
pub fn counts() -> Counts {
    lock().functions.loopback.counts()
}
