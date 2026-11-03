//! Ed25519, from RFC 8032. Signing is constant time; verifying isn't, as nothing it works on is secret.
//!
//! Verification is dalek's `verify_strict`: it refuses a signature whose `S` isn't reduced, and public keys
//! and `R`s of small order, so that a message has one valid signature per key and no key signs everything.

use ed25519_dalek::Signer;

pub const PUBLIC_KEY_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;

/// A signature that isn't this key's of this message, or a public key that isn't a point.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BadSignature;

/// A key that signs, from its 32-byte seed. dalek's wipes itself when it's dropped.
pub struct SigningKey(ed25519_dalek::SigningKey);

impl SigningKey {
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(ed25519_dalek::SigningKey::from_bytes(seed))
    }

    pub fn public_key(&self) -> [u8; PUBLIC_KEY_LEN] {
        self.0.verifying_key().to_bytes()
    }

    pub fn sign(&self, message: &[u8]) -> [u8; SIGNATURE_LEN] {
        self.0.sign(message).to_bytes()
    }
}

impl core::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SigningKey")
    }
}

/// Whether `signature` is `public_key`'s, of `message`.
pub fn verify(
    public_key: &[u8; PUBLIC_KEY_LEN],
    message: &[u8],
    signature: &[u8; SIGNATURE_LEN],
) -> Result<(), BadSignature> {
    let key = ed25519_dalek::VerifyingKey::from_bytes(public_key).map_err(|_| BadSignature)?;
    let signature = ed25519_dalek::Signature::from_bytes(signature);
    key.verify_strict(message, &signature).map_err(|_| BadSignature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_8032() {
        crate::kat::ed25519().unwrap();
    }

    #[test]
    fn a_signature_is_only_for_its_message_and_key() {
        let key = SigningKey::from_seed(&[3; 32]);
        let other = SigningKey::from_seed(&[4; 32]);
        let signature = key.sign(b"message");
        assert_eq!(verify(&key.public_key(), b"message", &signature), Ok(()));
        assert_eq!(verify(&key.public_key(), b"messagf", &signature), Err(BadSignature));
        assert_eq!(verify(&other.public_key(), b"message", &signature), Err(BadSignature));
        for bit in 0..512 {
            let mut changed = signature;
            changed[bit / 8] ^= 1 << (bit % 8);
            assert_eq!(
                verify(&key.public_key(), b"message", &changed),
                Err(BadSignature),
                "bit {bit}"
            );
        }
    }

    /// S + L, which a lax verifier would take as S: the same signature written another way.
    #[test]
    fn an_unreduced_s_is_refused() {
        const L: [u8; 32] = [
            0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
        ];
        let key = SigningKey::from_seed(&[5; 32]);
        let mut signature = key.sign(b"m");
        let mut carry = 0u16;
        for (s, l) in signature[32..].iter_mut().zip(L) {
            let sum = u16::from(*s) + u16::from(l) + carry;
            *s = sum as u8;
            carry = sum >> 8;
        }
        assert_eq!(verify(&key.public_key(), b"m", &signature), Err(BadSignature));
    }

    /// The identity as a public key: every signature with R the identity and S zero would do for it.
    #[test]
    fn a_small_order_key_is_refused() {
        let mut identity = [0; 32];
        identity[0] = 1;
        let mut signature = [0; 64];
        signature[0] = 1;
        assert_eq!(verify(&identity, b"anything", &signature), Err(BadSignature));
    }
}
