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

/// Key agreement's public key for a secret scalar: `x` then `y`, 32 bytes each, big-endian, as Bluetooth's SMP
/// takes them. None if the secret isn't a scalar in 1..n.
pub fn ecdh_public_key(secret: &[u8; 32]) -> Option<[u8; 64]> {
    use p256::elliptic_curve::sec1::ToSec1Point;
    let secret = p256::SecretKey::from_slice(secret).ok()?;
    let point = secret.public_key().to_sec1_point(false);
    let mut out = [0; 64];
    out.copy_from_slice(&point.as_bytes()[1..]);
    Some(out)
}

/// ECDH, SP 800-56A's primitive: the `x` coordinate of the peer's point times the secret, big-endian. None if the
/// secret isn't a scalar, or the peer's key isn't a point on the curve, which a peer could otherwise use to learn the
/// secret a bit at a time.
pub fn ecdh(secret: &[u8; 32], peer: &[u8; 64]) -> Option<[u8; 32]> {
    use p256::elliptic_curve::point::AffineCoordinates;
    let secret = p256::SecretKey::from_slice(secret).ok()?;
    let mut sec1 = [0u8; 65];
    sec1[0] = 0x04;
    sec1[1..].copy_from_slice(peer);
    let peer = p256::PublicKey::from_sec1_bytes(&sec1).ok()?;
    let shared = (peer.to_projective() * *secret.to_nonzero_scalar()).to_affine();
    let mut out = [0; 32];
    out.copy_from_slice(shared.x().as_ref());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;

    #[test]
    fn rfc_6979() {
        crate::kat::p256().unwrap();
    }

    /// Bluetooth's SMP debug keys, Vol 3 Part H 2.3.5.6.1: each private key's public key, and their DHKey.
    #[test]
    fn ecdh_agrees_on_the_smp_debug_keys() {
        use crate::testutil::hex;
        let a: [u8; 32] = hex("3f49f6d4 a3c55f38 74c9b3e3 d2103f50 4aff607b eb40b799 5899b8a6 cd3c1abd");
        let b: [u8; 32] = hex("55188b3d 32f6bb9a 900afcfb eed4e72a 59cb9ac2 f19d7cfb 6b4fdd49 f47fc5fd");
        let public_a = super::ecdh_public_key(&a).unwrap();
        let public_b = super::ecdh_public_key(&b).unwrap();
        assert_eq!(
            public_a,
            hex::<64>(concat!(
                "20b003d2 f297be2c 5e2c83a7 e9f9a5b9 eff49111 acf4fddb cc030148 0e359de6",
                "dc809c49 652aeb6d 63329abf 5a52155c 766345c2 8fed3024 741c8ed0 1589d28b"
            ))
        );
        let dhkey: [u8; 32] = hex("ec0234a3 57c8ad05 341010a6 0a397d9b 99796b13 b4f866f1 868d34f3 73bfa698");
        assert_eq!(super::ecdh(&a, &public_b), Some(dhkey));
        assert_eq!(super::ecdh(&b, &public_a), Some(dhkey));
        let mut off_curve = public_b;
        off_curve[63] ^= 1;
        assert_eq!(super::ecdh(&a, &off_curve), None, "a point not on the curve");
        assert_eq!(super::ecdh_public_key(&[0; 32]), None, "zero isn't a scalar");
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
