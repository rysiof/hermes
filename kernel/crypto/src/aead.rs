//! Authenticated encryption: AES-GCM (NIST SP 800-38D) with 128- and 256-bit keys, and ChaCha20-Poly1305
//! (RFC 8439). Each has a 96-bit nonce and a 128-bit tag, as TLS uses them.
//!
//! All three are constant time here. AES is RustCrypto's fixsliced software AES, which has no tables, and
//! GHASH is its portable POLYVAL, which multiplies without branching on the data. Opening checks the tag
//! before anything is decrypted, so nothing unauthentic is ever seen: on failure the buffer is zeroed.
//!
//! A nonce must never be used twice with the same key. Nothing here can tell if it is.

use aes_gcm::aead::{AeadInOut, KeyInit};
use zeroize::Zeroize;

pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;

/// The tag isn't the one the key, nonce, data and additional data make together.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Unauthentic;

/// What all three have in common, for code that doesn't mind which.
pub trait Aead {
    /// Encrypts `data` in place, and returns the tag for it and `aad`.
    fn seal(&self, nonce: &[u8; NONCE_LEN], aad: &[u8], data: &mut [u8]) -> [u8; TAG_LEN];

    /// Decrypts `data` in place if `tag` is right for it and `aad`, and otherwise zeroes it.
    fn open(
        &self,
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        data: &mut [u8],
        tag: &[u8; TAG_LEN],
    ) -> Result<(), Unauthentic>;
}

macro_rules! aead_with {
    ($(#[$doc:meta])* $name:ident, $inner:ty, $key:expr) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub struct $name($inner);

        impl $name {
            pub const KEY_LEN: usize = $key;

            pub fn new(key: &[u8; $key]) -> Self {
                Self(<$inner>::new(key.into()))
            }
        }

        impl Aead for $name {
            fn seal(&self, nonce: &[u8; NONCE_LEN], aad: &[u8], data: &mut [u8]) -> [u8; TAG_LEN] {
                self.0
                    .encrypt_inout_detached(nonce.into(), aad, data.into())
                    .expect("TLS's records are far below the limit")
                    .into()
            }

            fn open(&self, nonce: &[u8; NONCE_LEN], aad: &[u8], data: &mut [u8], tag: &[u8; TAG_LEN]) -> Result<(), Unauthentic> {
                let result = self.0.decrypt_inout_detached(nonce.into(), aad, (&mut *data).into(), tag.into());
                if result.is_err() {
                    data.zeroize();
                }
                result.map_err(|_| Unauthentic)
            }
        }

        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(stringify!($name))
            }
        }
    };
}

aead_with!(
    /// AES-128-GCM.
    Aes128Gcm,
    aes_gcm::Aes128Gcm,
    16
);
aead_with!(
    /// AES-256-GCM.
    Aes256Gcm,
    aes_gcm::Aes256Gcm,
    32
);
aead_with!(
    /// ChaCha20-Poly1305.
    ChaCha20Poly1305,
    chacha20poly1305::ChaCha20Poly1305,
    32
);

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::testutil::Rsp;
    use std::vec::Vec;

    #[test]
    fn rfc_8439_and_nist_examples() {
        crate::kat::aead().unwrap();
    }

    fn gcm(key: &[u8]) -> Box<dyn Aead> {
        match key.len() {
            16 => Box::new(Aes128Gcm::new(key.try_into().unwrap())),
            32 => Box::new(Aes256Gcm::new(key.try_into().unwrap())),
            _ => unreachable!(),
        }
    }
    use std::boxed::Box;

    /// NIST's encryption cases, with 96-bit nonces and whole tags, each sealed and then opened again.
    #[test]
    fn nist_gcm_encryption() {
        let mut count = 0;
        for file in ["gcmEncryptExtIV128.rsp", "gcmEncryptExtIV256.rsp"] {
            for case in Rsp::load(file).cases() {
                let aead = gcm(&case.bytes("Key"));
                let nonce: [u8; 12] = case.bytes("IV").try_into().unwrap();
                let mut data = case.bytes("PT");
                let tag = aead.seal(&nonce, &case.bytes("AAD"), &mut data);
                assert_eq!(data, case.bytes("CT"), "{file} {}", case.get("Count"));
                assert_eq!(tag.as_slice(), case.bytes("Tag").as_slice());
                assert_eq!(aead.open(&nonce, &case.bytes("AAD"), &mut data, &tag), Ok(()));
                assert_eq!(data, case.bytes("PT"));
                count += 1;
            }
        }
        assert!(count >= 100, "only {count}");
    }

    /// NIST's decryption cases, a good share of which have to fail.
    #[test]
    fn nist_gcm_decryption() {
        let (mut good, mut bad) = (0, 0);
        for file in ["gcmDecrypt128.rsp", "gcmDecrypt256.rsp"] {
            for case in Rsp::load(file).cases() {
                let aead = gcm(&case.bytes("Key"));
                let nonce: [u8; 12] = case.bytes("IV").try_into().unwrap();
                let tag: [u8; 16] = case.bytes("Tag").try_into().unwrap();
                let mut data = case.bytes("CT");
                let result = aead.open(&nonce, &case.bytes("AAD"), &mut data, &tag);
                if case.has("FAIL") {
                    assert_eq!(result, Err(Unauthentic), "{file} {}", case.get("Count"));
                    assert!(data.iter().all(|&byte| byte == 0));
                    bad += 1;
                } else {
                    assert_eq!(result, Ok(()), "{file} {}", case.get("Count"));
                    assert_eq!(data, case.bytes("PT"));
                    good += 1;
                }
            }
        }
        assert!(good > 20 && bad > 20, "{good} good and {bad} bad");
    }

    /// Every bit of the ciphertext, the tag and the additional data matters, for each.
    #[test]
    fn any_bit_changed_is_refused() {
        let aeads: [Box<dyn Aead>; 3] = [
            Box::new(Aes128Gcm::new(&[7; 16])),
            Box::new(Aes256Gcm::new(&[7; 32])),
            Box::new(ChaCha20Poly1305::new(&[7; 32])),
        ];
        let nonce = [9; 12];
        let aad = *b"header";
        for aead in &aeads {
            let mut sealed: Vec<u8> = (0..40).collect();
            let tag = aead.seal(&nonce, &aad, &mut sealed);
            let whole = [sealed.as_slice(), &tag, &aad].concat();
            for bit in 0..whole.len() * 8 {
                let mut changed = whole.clone();
                changed[bit / 8] ^= 1 << (bit % 8);
                let (data, rest) = changed.split_at_mut(40);
                let (tag, aad) = rest.split_at(16);
                let result = aead.open(&nonce, aad, data, tag.try_into().unwrap());
                assert_eq!(result, Err(Unauthentic), "bit {bit}");
            }
            let mut nonce_changed = nonce;
            nonce_changed[11] ^= 1;
            let mut data = sealed.clone();
            assert_eq!(aead.open(&nonce_changed, &aad, &mut data, &tag), Err(Unauthentic));
        }
    }
}
