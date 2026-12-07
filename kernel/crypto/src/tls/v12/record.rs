//! TLS 1.2's AEAD record protection (RFC 5246 §6.2.3.3), for one direction: AES-GCM (RFC 5288) and
//! AES-CCM (RFC 6655) with a 4-byte implicit salt and an 8-byte explicit nonce in each record, which is
//! the record's sequence number here; ChaCha20-Poly1305 (RFC 7905) with a 12-byte IV that the sequence
//! number is XORed into, as in TLS 1.3, and nothing explicit. The additional data is the sequence number,
//! the record's type and version, and the plaintext's length. DTLS's sequence number is its epoch and its
//! 48-bit sequence number together (RFC 6347 §4.1.2.1), so the same code does both.

use crate::aead::{Aead, Aes128Gcm, Aes256Gcm, ChaCha20Poly1305, Unauthentic};
use crate::ccm::Aes128Ccm;
use zeroize::Zeroize;

/// What a suite protects records with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bulk {
    Aes128Gcm,
    Aes256Gcm,
    ChaCha20Poly1305,
    /// AES-128-CCM with an 8-byte tag.
    Aes128Ccm8,
}

impl Bulk {
    pub const fn key_len(self) -> usize {
        match self {
            Bulk::Aes128Gcm | Bulk::Aes128Ccm8 => 16,
            Bulk::Aes256Gcm | Bulk::ChaCha20Poly1305 => 32,
        }
    }

    /// The implicit part of the nonce, from the key block.
    pub const fn iv_len(self) -> usize {
        match self {
            Bulk::ChaCha20Poly1305 => 12,
            _ => 4,
        }
    }

    /// What each record carries of the nonce.
    pub const fn explicit_len(self) -> usize {
        match self {
            Bulk::ChaCha20Poly1305 => 0,
            _ => 8,
        }
    }

    pub const fn tag_len(self) -> usize {
        match self {
            Bulk::Aes128Ccm8 => 8,
            _ => 16,
        }
    }

    /// What protection adds to a record's plaintext.
    pub const fn overhead(self) -> usize {
        self.explicit_len() + self.tag_len()
    }
}

enum Cipher {
    Aes128Gcm(Aes128Gcm),
    Aes256Gcm(Aes256Gcm),
    ChaCha20Poly1305(ChaCha20Poly1305),
    Aes128Ccm8(Aes128Ccm),
}

/// One direction's keys.
pub struct Protection {
    bulk: Bulk,
    cipher: Cipher,
    iv: [u8; 12],
}

impl core::fmt::Debug for Protection {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Protection({:?})", self.bulk)
    }
}

/// The additional data: sequence number, type, version and the plaintext's length.
fn additional(sequence: u64, content: u8, version: u16, length: usize) -> [u8; 13] {
    let mut aad = [0; 13];
    aad[..8].copy_from_slice(&sequence.to_be_bytes());
    aad[8] = content;
    aad[9..11].copy_from_slice(&version.to_be_bytes());
    aad[11..].copy_from_slice(&(length as u16).to_be_bytes());
    aad
}

impl Protection {
    /// From this direction's key and implicit IV, as the key block has them.
    pub fn new(bulk: Bulk, key: &[u8], iv: &[u8]) -> Self {
        assert!(key.len() == bulk.key_len() && iv.len() == bulk.iv_len());
        let cipher = match bulk {
            Bulk::Aes128Gcm => Cipher::Aes128Gcm(Aes128Gcm::new(key.try_into().expect("16 bytes"))),
            Bulk::Aes256Gcm => Cipher::Aes256Gcm(Aes256Gcm::new(key.try_into().expect("32 bytes"))),
            Bulk::ChaCha20Poly1305 => {
                Cipher::ChaCha20Poly1305(ChaCha20Poly1305::new(key.try_into().expect("32 bytes")))
            }
            Bulk::Aes128Ccm8 => Cipher::Aes128Ccm8(Aes128Ccm::new(key.try_into().expect("16 bytes"))),
        };
        let mut implicit = [0; 12];
        implicit[..iv.len()].copy_from_slice(iv);
        Self {
            bulk,
            cipher,
            iv: implicit,
        }
    }

    pub fn bulk(&self) -> Bulk {
        self.bulk
    }

    /// The nonce for `sequence`, given the explicit part a record carries, if it carries one.
    fn nonce(&self, sequence: u64, explicit: &[u8]) -> [u8; 12] {
        let mut nonce = self.iv;
        if self.bulk.explicit_len() == 0 {
            nonce[4..]
                .iter_mut()
                .zip(sequence.to_be_bytes())
                .for_each(|(byte, s)| *byte ^= s);
        } else {
            nonce[4..].copy_from_slice(explicit);
        }
        nonce
    }

    /// Protects a record whose body is laid out in `body` as the explicit nonce's room, the plaintext,
    /// and the tag's room, `plain` bytes of plaintext: what goes on the wire after the header.
    pub fn seal(&self, sequence: u64, content: u8, version: u16, body: &mut [u8], plain: usize) {
        let (explicit_len, tag_len) = (self.bulk.explicit_len(), self.bulk.tag_len());
        assert_eq!(body.len(), explicit_len + plain + tag_len);
        let explicit = sequence.to_be_bytes();
        body[..explicit_len].copy_from_slice(&explicit[..explicit_len]);
        let nonce = self.nonce(sequence, &explicit);
        let aad = additional(sequence, content, version, plain);
        let (data, tag) = body[explicit_len..].split_at_mut(plain);
        match &self.cipher {
            Cipher::Aes128Gcm(aead) => tag.copy_from_slice(&aead.seal(&nonce, &aad, data)),
            Cipher::Aes256Gcm(aead) => tag.copy_from_slice(&aead.seal(&nonce, &aad, data)),
            Cipher::ChaCha20Poly1305(aead) => tag.copy_from_slice(&aead.seal(&nonce, &aad, data)),
            Cipher::Aes128Ccm8(ccm) => ccm.seal_with(&nonce, &aad, data, tag),
        }
    }

    /// Opens a record's body in place, and says where in it the plaintext is. Nothing's left in it that
    /// wasn't authentic: on failure what was there is zeroed.
    pub fn open(
        &self,
        sequence: u64,
        content: u8,
        version: u16,
        body: &mut [u8],
    ) -> Result<core::ops::Range<usize>, Unauthentic> {
        let (explicit_len, tag_len) = (self.bulk.explicit_len(), self.bulk.tag_len());
        if body.len() < explicit_len + tag_len {
            body.zeroize();
            return Err(Unauthentic);
        }
        let plain = body.len() - explicit_len - tag_len;
        let nonce = self.nonce(sequence, &body[..explicit_len]);
        let aad = additional(sequence, content, version, plain);
        let (data, tag) = body[explicit_len..].split_at_mut(plain);
        let result = match &self.cipher {
            Cipher::Aes128Gcm(aead) => aead.open(&nonce, &aad, data, (&*tag).try_into().expect("16 bytes")),
            Cipher::Aes256Gcm(aead) => aead.open(&nonce, &aad, data, (&*tag).try_into().expect("16 bytes")),
            Cipher::ChaCha20Poly1305(aead) => aead.open(&nonce, &aad, data, (&*tag).try_into().expect("16 bytes")),
            Cipher::Aes128Ccm8(ccm) => ccm.open_with(&nonce, &aad, data, tag),
        };
        result.map(|()| explicit_len..explicit_len + plain)
    }
}

impl Drop for Protection {
    fn drop(&mut self) {
        self.iv.zeroize();
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    const ALL: [Bulk; 4] = [
        Bulk::Aes128Gcm,
        Bulk::Aes256Gcm,
        Bulk::ChaCha20Poly1305,
        Bulk::Aes128Ccm8,
    ];

    fn keys(bulk: Bulk) -> Protection {
        let key: Vec<u8> = (0..bulk.key_len() as u8).collect();
        let iv: Vec<u8> = (0..bulk.iv_len() as u8).map(|b| b ^ 0x5a).collect();
        Protection::new(bulk, &key, &iv)
    }

    fn sealed(protection: &Protection, sequence: u64, plain: &[u8]) -> Vec<u8> {
        let bulk = protection.bulk();
        let mut body = std::vec![0; bulk.overhead() + plain.len()];
        body[bulk.explicit_len()..bulk.explicit_len() + plain.len()].copy_from_slice(plain);
        protection.seal(sequence, 23, 0x0303, &mut body, plain.len());
        body
    }

    #[test]
    fn what_is_sealed_opens_and_nothing_else() {
        for bulk in ALL {
            let protection = keys(bulk);
            let body = sealed(&protection, 7, b"hello, record");
            let mut copy = body.clone();
            let range = protection.open(7, 23, 0x0303, &mut copy).unwrap();
            assert_eq!(&copy[range], b"hello, record");
            // Any bit of it, or another sequence number, type or version, and it's refused and wiped.
            for bit in 0..body.len() * 8 {
                let mut changed = body.clone();
                changed[bit / 8] ^= 1 << (bit % 8);
                assert_eq!(
                    protection.open(7, 23, 0x0303, &mut changed),
                    Err(Unauthentic),
                    "{bulk:?} bit {bit}"
                );
                let data = bulk.explicit_len()..body.len() - bulk.tag_len();
                assert!(changed[data].iter().all(|&b| b == 0), "{bulk:?} bit {bit} left unwiped");
            }
            for (sequence, content, version) in [(8, 23, 0x0303), (7, 22, 0x0303), (7, 23, 0xfefd)] {
                let mut copy = body.clone();
                assert_eq!(protection.open(sequence, content, version, &mut copy), Err(Unauthentic));
            }
            let mut short = std::vec![0; bulk.overhead() - 1];
            assert_eq!(protection.open(7, 23, 0x0303, &mut short), Err(Unauthentic));
        }
    }

    /// The nonce is the sequence number: explicit in each AES record, and XORed into ChaCha20's IV.
    #[test]
    fn the_nonce_is_the_sequence_number() {
        for bulk in [Bulk::Aes128Gcm, Bulk::Aes128Ccm8] {
            let body = sealed(&keys(bulk), 0x0102_0304_0506_0708, b"x");
            assert_eq!(body[..8], [1, 2, 3, 4, 5, 6, 7, 8]);
        }
        let chacha = keys(Bulk::ChaCha20Poly1305);
        assert_eq!(sealed(&chacha, 1, b"x").len(), 1 + 16);
        assert_ne!(sealed(&chacha, 1, b"x"), sealed(&chacha, 2, b"x"));
    }
}
