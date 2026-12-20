//! Cryptography in software, for `hermes::crypto` and `hermes::net::tls`.
//!
//! The primitives are RustCrypto's and dalek's crates, each built with its portable backend, which is the
//! one that's constant time on every target and keeps out of vector registers that kernel threads don't
//! save. What's here is the shape Hermes wants on top of them: fixed-size arrays rather than generic ones,
//! errors of a type per thing that can go wrong, and secrets wiped when they're dropped. Then what no crate
//! here does: HMAC-DRBG, a DER and X.509 reader, TLS 1.3, and the signature on a loadable module.
//!
//! None of it sees Kconfig, so all of it runs on the host. See DESIGN.md §7.37 for what is and isn't
//! constant time.
#![no_std]
#![forbid(unsafe_code)]

pub mod aead;
pub mod aes;
pub mod blake2s;
pub mod ccm;
pub mod cmac;
pub mod ct;
pub mod der;
pub mod drbg;
pub mod ed25519;
pub mod hash;
pub mod hkdf;
pub mod hmac;
pub mod kat;
pub mod lorawan;
pub mod module_sig;
pub mod p256;
pub mod ssh;
pub mod tls;
pub mod wireguard;
pub mod x25519;
pub mod x509;

#[cfg(test)]
mod testutil;
