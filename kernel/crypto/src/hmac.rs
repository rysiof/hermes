//! HMAC, from RFC 2104, over SHA-256, SHA-384 and SHA-512. Checking a tag compares in constant time.

use hmac::{KeyInit, Mac};

/// A tag that isn't the one the key and the message make.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BadTag;

macro_rules! hmac_with {
    ($(#[$doc:meta])* $name:ident, $hash:ty, $len:expr) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub struct $name(hmac::Hmac<$hash>);

        impl $name {
            pub const OUTPUT: usize = $len;

            /// HMAC takes keys of any length: longer than a block, they're hashed first.
            pub fn new(key: &[u8]) -> Self {
                Self(hmac::Hmac::<$hash>::new_from_slice(key).expect("HMAC takes any length of key"))
            }

            pub fn update(&mut self, data: &[u8]) {
                self.0.update(data);
            }

            pub fn finish(self) -> [u8; $len] {
                self.0.finalize().into_bytes().into()
            }

            /// Whether `tag` is right, all of it or as many of its first bytes as it has, which is how
            /// RFC 2104 truncates. An empty `tag` is never right.
            pub fn verify(self, tag: &[u8]) -> Result<(), BadTag> {
                if tag.is_empty() || tag.len() > $len {
                    return Err(BadTag);
                }
                let full = self.finish();
                if crate::ct::eq(&full[..tag.len()], tag) { Ok(()) } else { Err(BadTag) }
            }

            /// The tag of `data` under `key`, all at once.
            pub fn mac(key: &[u8], data: &[u8]) -> [u8; $len] {
                let mut mac = Self::new(key);
                mac.update(data);
                mac.finish()
            }
        }

        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(stringify!($name))
            }
        }
    };
}

hmac_with!(
    /// HMAC-SHA-256.
    HmacSha256,
    sha2::Sha256,
    32
);
hmac_with!(
    /// HMAC-SHA-384.
    HmacSha384,
    sha2::Sha384,
    48
);
hmac_with!(
    /// HMAC-SHA-512.
    HmacSha512,
    sha2::Sha512,
    64
);

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    HmacSha256::mac(key, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_4231() {
        crate::kat::hmac().unwrap();
    }

    #[test]
    fn a_tag_one_bit_out_is_refused() {
        let tag = hmac_sha256(b"key", b"message");
        for bit in 0..256 {
            let mut wrong = tag;
            wrong[bit / 8] ^= 1 << (bit % 8);
            let mut mac = HmacSha256::new(b"key");
            mac.update(b"message");
            assert_eq!(mac.verify(&wrong), Err(BadTag));
        }
        let mut mac = HmacSha256::new(b"key");
        mac.update(b"message");
        assert_eq!(mac.clone().verify(&tag), Ok(()));
        assert_eq!(mac.clone().verify(&tag[..16]), Ok(()));
        assert_eq!(mac.clone().verify(&[]), Err(BadTag));
        assert_eq!(mac.verify(&[tag.as_slice(), &[0]].concat()), Err(BadTag));
    }
}
