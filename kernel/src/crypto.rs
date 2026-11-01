//! Encryption, as Zephyr's: find a device by its devicetree label, begin a session, and run it.

use hermes_drivers::crypto::CryptoRef;
pub use hermes_kcore::crypto::{Algorithm, Crypto, CryptoError, Direction, Session};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<CryptoRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<CryptoRef>().copied())?
}
