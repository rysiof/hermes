//! Cryptography: by a device, as Zephyr's `crypto` class has it, and in software.
//!
//! A device is found by its devicetree label, and then a session is begun and run. That's
//! `CONFIG_CRYPTO`, and only AES, as that's all the one device here does.
//!
//! In software there's SHA-2, HMAC, HKDF, AES-GCM, ChaCha20-Poly1305, X25519, Ed25519 and P-256
//! signatures, from `hermes_crypto`, which are plain code: there whatever the configuration, and free if
//! nothing calls them. [`rng`] is the one with state, and a Kconfig symbol, `CONFIG_CSPRNG`. See DESIGN.md
//! §7.37 for what's constant time and what's been checked.

pub use hermes_crypto::{aead, ct, ed25519, hash, hkdf, hmac, p256, x25519};

#[cfg(CONFIG_CRYPTO)]
pub use hermes_kcore::crypto::{Algorithm, Crypto, CryptoError, Direction, Session};

#[cfg(CONFIG_CSPRNG)]
pub mod rng;

/// What's labelled this in the devicetree, if it's started.
#[cfg(CONFIG_CRYPTO)]
pub fn get(name: &str) -> Option<hermes_drivers::crypto::CryptoRef> {
    let device = crate::device::get(name)?;
    device
        .is_ready()
        .then(|| device.api::<hermes_drivers::crypto::CryptoRef>().copied())?
}
