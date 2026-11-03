//! HKDF, from RFC 5869, with SHA-256 and SHA-384: extracting a key from what's been agreed, then expanding
//! it into as many keys as are wanted.

/// More was asked for than HKDF can give: 255 times the hash's size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TooLong;

macro_rules! hkdf_with {
    ($extract:ident, $expand:ident, $hash:ty, $len:expr) => {
        /// The pseudorandom key from `ikm`, with `salt`, which may be empty.
        pub fn $extract(salt: &[u8], ikm: &[u8]) -> [u8; $len] {
            let (prk, _) = hkdf::Hkdf::<$hash>::extract(Some(salt), ikm);
            prk.into()
        }

        /// Fills `out` from `prk`, for the purpose that `info` says, which is all of its pieces one after
        /// another, as TLS's labels are.
        pub fn $expand(prk: &[u8; $len], info: &[&[u8]], out: &mut [u8]) -> Result<(), TooLong> {
            let hkdf = hkdf::Hkdf::<$hash>::from_prk(prk).expect("a whole hash is a pseudorandom key");
            hkdf.expand_multi_info(info, out).map_err(|_| TooLong)
        }
    };
}

hkdf_with!(extract_sha256, expand_sha256, sha2::Sha256, 32);
hkdf_with!(extract_sha384, expand_sha384, sha2::Sha384, 48);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_5869() {
        crate::kat::hkdf().unwrap();
    }

    #[test]
    fn no_more_than_255_hashes() {
        let prk = extract_sha256(b"", b"ikm");
        let mut out = [0; 255 * 32 + 1];
        assert_eq!(expand_sha256(&prk, &[], &mut out[..255 * 32]), Ok(()));
        assert_eq!(expand_sha256(&prk, &[], &mut out), Err(TooLong));
    }

    #[test]
    fn info_in_pieces_is_info_all_at_once() {
        let prk = extract_sha256(b"salt", b"ikm");
        let (mut whole, mut pieces) = ([0; 50], [0; 50]);
        expand_sha256(&prk, &[b"abcdef"], &mut whole).unwrap();
        expand_sha256(&prk, &[b"ab", b"", b"cdef"], &mut pieces).unwrap();
        assert_eq!(whole, pieces);
    }
}
