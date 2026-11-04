//! ECDSA on NIST P-256 (FIPS 186-5): checking signatures, what most certificates and TLS servers have, and
//! making them, for the Secure image's keys and its attestation tokens.
//!
//! Verification works on nothing secret, and so needn't be constant time. Signing is p256's, with `k` from
//! RFC 6979, so a signature never depends on a random number generator's quality, and is the same each
//! time for a key and message. A public key is SEC 1's encoding, compressed or not; a signature is DER's
//! `Ecdsa-Sig-Value`, as X.509 and TLS write it, or `r` and `s` of 32 bytes each.

use p256::ecdsa::signature::hazmat::{PrehashSigner, PrehashVerifier};
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, VerifyingKey};

/// The length of an uncompressed SEC 1 public key: 0x04, then `x` and `y`.
pub const PUBLIC_KEY_LEN: usize = 65;
/// The length of a signature as `r` then `s`.
pub const SIGNATURE_LEN: usize = 64;

/// A secret that isn't a scalar in 1..n, or a digest too short to sign.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BadKey;

/// A key that signs, from its 32-byte big-endian secret scalar. p256's wipes itself when it's dropped.
pub struct SigningKey(p256::ecdsa::SigningKey);

impl SigningKey {
    pub fn from_secret(secret: &[u8; 32]) -> Result<Self, BadKey> {
        p256::ecdsa::SigningKey::from_slice(secret)
            .map(Self)
            .map_err(|_| BadKey)
    }

    /// Uncompressed, as SEC 1 writes it.
    pub fn public_key(&self) -> [u8; PUBLIC_KEY_LEN] {
        let point = self.0.verifying_key().to_sec1_point(false);
        let mut out = [0; PUBLIC_KEY_LEN];
        out.copy_from_slice(point.as_bytes());
        out
    }

    /// The signature of `message` hashed with SHA-256, as `r` then `s`.
    pub fn sign_sha256(&self, message: &[u8]) -> [u8; SIGNATURE_LEN] {
        let signature: Signature = self.0.sign(message);
        signature.to_bytes().into()
    }

    /// The signature of a message whose hash is `digest`, of at least 16 bytes, as `r` then `s`.
    pub fn sign_digest(&self, digest: &[u8]) -> Result<[u8; SIGNATURE_LEN], BadKey> {
        let signature: Signature = self.0.sign_prehash(digest).map_err(|_| BadKey)?;
        Ok(signature.to_bytes().into())
    }
}

impl core::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SigningKey")
    }
}

/// A signature that isn't this key's of this message, or a key or signature that's malformed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BadSignature;

/// How a signature is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Der,
    /// `r` then `s`, 32 bytes each, big-endian.
    Fixed,
}

fn key(public_key: &[u8]) -> Result<VerifyingKey, BadSignature> {
    VerifyingKey::from_sec1_bytes(public_key).map_err(|_| BadSignature)
}

fn signature(bytes: &[u8], encoding: Encoding) -> Result<Signature, BadSignature> {
    match encoding {
        Encoding::Der => Signature::from_der(bytes),
        Encoding::Fixed => Signature::from_slice(bytes),
    }
    .map_err(|_| BadSignature)
}

/// Whether `bytes` is `public_key`'s signature of `message` hashed with SHA-256.
pub fn verify_sha256(public_key: &[u8], message: &[u8], bytes: &[u8], encoding: Encoding) -> Result<(), BadSignature> {
    key(public_key)?
        .verify(message, &signature(bytes, encoding)?)
        .map_err(|_| BadSignature)
}

/// Whether `bytes` is `public_key`'s signature of a message whose hash is `digest`, of any length: one of
/// SHA-384 is cut to 256 bits, as FIPS 186 says.
pub fn verify_digest(public_key: &[u8], digest: &[u8], bytes: &[u8], encoding: Encoding) -> Result<(), BadSignature> {
    key(public_key)?
        .verify_prehash(digest, &signature(bytes, encoding)?)
        .map_err(|_| BadSignature)
}

/// Whether `public_key` is a point on the curve.
pub fn is_valid_key(public_key: &[u8]) -> bool {
    key(public_key).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;

    #[test]
    fn rfc_6979() {
        crate::kat::p256().unwrap();
    }

    /// RFC 6979's signatures are deterministic, so p256's signer has to come up with exactly them.
    #[test]
    fn rfc_6979_signatures_are_what_the_signer_makes() {
        let key = SigningKey::from_slice(crate::kat::vectors::RFC6979_P256_SECRET).unwrap();
        for (message, expected) in crate::kat::vectors::RFC6979_P256 {
            let signature: Signature = key.sign(message);
            assert_eq!(signature.to_bytes().as_slice(), expected);
        }
    }

    /// The wrapper's signatures are RFC 6979's too, and its public key the vector's.
    #[test]
    fn the_wrapper_signs_as_rfc_6979_says() {
        let secret: [u8; 32] = crate::kat::vectors::RFC6979_P256_SECRET.try_into().unwrap();
        let key = super::SigningKey::from_secret(&secret).unwrap();
        assert_eq!(key.public_key().as_slice(), crate::kat::vectors::RFC6979_P256_PUBLIC);
        for (message, expected) in crate::kat::vectors::RFC6979_P256 {
            assert_eq!(key.sign_sha256(message).as_slice(), expected);
            let digest = crate::hash::sha256(message);
            assert_eq!(key.sign_digest(&digest).unwrap().as_slice(), expected);
            assert_eq!(
                verify_sha256(&key.public_key(), message, expected, Encoding::Fixed),
                Ok(())
            );
        }
        assert!(super::SigningKey::from_secret(&[0; 32]).is_err());
        assert!(super::SigningKey::from_secret(&[0xff; 32]).is_err());
    }

    #[test]
    fn any_bit_changed_is_refused() {
        let secret = SigningKey::from_slice(&[0x11; 32]).unwrap();
        let public = secret.verifying_key().to_sec1_point(false);
        let signature: Signature = secret.sign(b"message");
        let der = signature.to_der();
        assert_eq!(
            verify_sha256(public.as_bytes(), b"message", der.as_bytes(), Encoding::Der),
            Ok(())
        );
        let fixed = signature.to_bytes();
        for bit in 0..512 {
            let mut changed = fixed;
            changed[bit / 8] ^= 1 << (bit % 8);
            assert_eq!(
                verify_sha256(public.as_bytes(), b"message", &changed, Encoding::Fixed),
                Err(BadSignature)
            );
        }
        assert_eq!(
            verify_sha256(public.as_bytes(), b"massage", &fixed, Encoding::Fixed),
            Err(BadSignature)
        );
        let mut not_a_point = public.as_bytes().to_vec();
        not_a_point[40] ^= 1;
        assert!(!is_valid_key(&not_a_point));
        assert_eq!(
            verify_sha256(&not_a_point, b"message", &fixed, Encoding::Fixed),
            Err(BadSignature)
        );
    }

    /// A zero `r` or `s` would let anything through in a careless verifier.
    #[test]
    fn zeros_are_refused() {
        let public = crate::kat::vectors::RFC6979_P256_PUBLIC;
        let mut zero_r = [0; 64];
        zero_r[63] = 1;
        let mut zero_s = [0; 64];
        zero_s[31] = 1;
        for bytes in [[0; 64], zero_r, zero_s] {
            assert_eq!(
                verify_sha256(public, b"sample", &bytes, Encoding::Fixed),
                Err(BadSignature)
            );
        }
    }
}
