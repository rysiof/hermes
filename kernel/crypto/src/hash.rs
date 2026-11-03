//! SHA-2, from FIPS 180-4: SHA-256, SHA-384 and SHA-512. Constant time, as SHA-2 has nothing in it that
//! depends on the data but its length.

macro_rules! sha2 {
    ($(#[$doc:meta])* $name:ident, $inner:ty, $len:expr, $block:expr) => {
        $(#[$doc])*
        #[derive(Clone, Default)]
        pub struct $name($inner);

        impl $name {
            /// How many bytes it produces.
            pub const OUTPUT: usize = $len;
            /// How many bytes it takes at a time, which is what HMAC pads its key to.
            pub const BLOCK: usize = $block;

            pub fn new() -> Self {
                Self::default()
            }

            pub fn update(&mut self, data: &[u8]) {
                sha2::Digest::update(&mut self.0, data);
            }

            pub fn finish(self) -> [u8; $len] {
                sha2::Digest::finalize(self.0).into()
            }

            /// What it comes to so far, leaving it to carry on.
            pub fn peek(&self) -> [u8; $len] {
                self.clone().finish()
            }

            /// The hash of `data`, all at once.
            pub fn digest(data: &[u8]) -> [u8; $len] {
                let mut hash = Self::new();
                hash.update(data);
                hash.finish()
            }
        }

        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(stringify!($name))
            }
        }
    };
}

sha2!(
    /// SHA-256.
    Sha256,
    sha2::Sha256,
    32,
    64
);
sha2!(
    /// SHA-384.
    Sha384,
    sha2::Sha384,
    48,
    128
);
sha2!(
    /// SHA-512.
    Sha512,
    sha2::Sha512,
    64,
    128
);

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data)
}

pub fn sha384(data: &[u8]) -> [u8; 48] {
    Sha384::digest(data)
}

pub fn sha512(data: &[u8]) -> [u8; 64] {
    Sha512::digest(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Rsp, hex};

    #[test]
    fn fips_180_4_examples() {
        crate::kat::sha2().unwrap();
    }

    #[test]
    fn a_million_as() {
        let mut hash = Sha256::new();
        for _ in 0..1000 {
            hash.update(&[b'a'; 1000]);
        }
        assert_eq!(
            hash.finish(),
            hex::<32>("cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0")
        );
    }

    #[test]
    fn piece_by_piece_is_all_at_once() {
        let data: [u8; 300] = core::array::from_fn(|i| i as u8);
        for split in [0, 1, 55, 56, 63, 64, 65, 127, 128, 129, 299, 300] {
            let mut hash = Sha512::new();
            hash.update(&data[..split]);
            let early = hash.peek();
            hash.update(&data[split..]);
            assert_eq!(hash.finish(), sha512(&data));
            assert_eq!(early, sha512(&data[..split]));
        }
    }

    fn nist_messages<const N: usize>(file: &str, digest: fn(&[u8]) -> [u8; N]) {
        let mut count = 0;
        for case in Rsp::load(file).cases() {
            let bits: usize = case.get("Len").parse().unwrap();
            let message = &case.bytes("Msg")[..bits / 8];
            assert_eq!(
                digest(message).as_slice(),
                case.bytes("MD").as_slice(),
                "{file} at {bits} bits"
            );
            count += 1;
        }
        assert!(count > 5, "{file} had {count}");
    }

    #[test]
    fn nist_short_and_long_messages() {
        nist_messages("SHA256ShortMsg.rsp", sha256);
        nist_messages("SHA256LongMsg.rsp", sha256);
        nist_messages("SHA384ShortMsg.rsp", sha384);
        nist_messages("SHA384LongMsg.rsp", sha384);
        nist_messages("SHA512ShortMsg.rsp", sha512);
        nist_messages("SHA512LongMsg.rsp", sha512);
    }

    /// The Monte Carlo test of the SHAVS, section 6.4: each checkpoint is a thousand hashes on from the last.
    fn nist_monte<const N: usize>(file: &str, digest: fn(&[u8]) -> [u8; N]) {
        let rsp = Rsp::load(file);
        let mut cases = rsp.cases();
        let mut seed = cases.next().unwrap().bytes("Seed");
        let mut checkpoints = 0;
        for case in cases {
            let mut md = [seed.clone(), seed.clone(), seed.clone()];
            for _ in 0..1000 {
                let input = [md[0].as_slice(), &md[1], &md[2]].concat();
                let next = digest(&input).to_vec();
                md = [md[1].clone(), md[2].clone(), next];
            }
            seed = md[2].clone();
            assert_eq!(seed, case.bytes("MD"), "{file} checkpoint {}", case.get("COUNT"));
            checkpoints += 1;
        }
        assert_eq!(checkpoints, 100);
    }

    #[test]
    fn nist_monte_carlo() {
        nist_monte("SHA256Monte.rsp", sha256);
        nist_monte("SHA384Monte.rsp", sha384);
        nist_monte("SHA512Monte.rsp", sha512);
    }
}
