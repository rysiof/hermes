//! X25519, from RFC 7748: Diffie-Hellman on Curve25519. Constant time: dalek's Montgomery ladder, on its
//! serial backend.

use zeroize::Zeroize;

/// The other side's key is one of the few that make every secret the same, all zeros, which RFC 7748 §6.1
/// and RFC 8446 §7.4.2 say to refuse.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LowOrder;

/// A secret scalar, wiped when it's dropped.
pub struct SecretKey([u8; 32]);

impl SecretKey {
    /// From 32 random bytes. Clamping is done when it's used, as RFC 7748 says.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn public_key(&self) -> [u8; 32] {
        x25519(self.0, BASEPOINT)
    }

    /// What this key and `peer`'s public key agree on.
    pub fn diffie_hellman(&self, peer: &[u8; 32]) -> Result<[u8; 32], LowOrder> {
        let shared = x25519(self.0, *peer);
        if crate::ct::eq(&shared, &[0; 32]) {
            Err(LowOrder)
        } else {
            Ok(shared)
        }
    }
}

impl Drop for SecretKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl core::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SecretKey")
    }
}

/// u = 9.
pub const BASEPOINT: [u8; 32] = x25519_dalek::X25519_BASEPOINT_BYTES;

/// The function itself, as RFC 7748 §5 has it: no check of the result.
pub fn x25519(scalar: [u8; 32], u: [u8; 32]) -> [u8; 32] {
    x25519_dalek::x25519(scalar, u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_7748() {
        crate::kat::x25519().unwrap();
    }

    /// RFC 7748 §5.2 goes on to a million, which takes too long to be worth it.
    #[test]
    fn rfc_7748_a_thousand_times() {
        crate::kat::x25519_iterated(1000).unwrap();
    }

    /// Points of small order, from the list in "May the Fourth Be With You" (Cremers and Jackson, 2019),
    /// some of which every secret maps to zero, and all of which have to be refused if they do.
    #[test]
    fn low_order_points_are_refused() {
        let zero = [0; 32];
        let mut one = [0; 32];
        one[0] = 1;
        let key = SecretKey::from_bytes([0x42; 32]);
        assert_eq!(key.diffie_hellman(&zero), Err(LowOrder));
        assert_eq!(key.diffie_hellman(&one), Err(LowOrder));
        // p, which is zero again once reduced.
        let mut p = [0xff; 32];
        p[0] = 0xed;
        p[31] = 0x7f;
        assert_eq!(key.diffie_hellman(&p), Err(LowOrder));
        assert!(key.diffie_hellman(&BASEPOINT).is_ok());
    }
}
