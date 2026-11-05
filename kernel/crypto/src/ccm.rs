//! AES-128 in CCM mode, RFC 3610, with IEEE 802.15.4's 13-byte nonce, so a two-byte length, and its
//! CCM*'s tags of 4, 8 or 16 bytes: what 802.15.4's frame security and Thread's MLE use. Held to OpenSSL's
//! CCM through pyca/cryptography's `AESCCM`. See docs/DESIGN.md §7.50.
//!
//! A nonce must never be used twice with the same key: 802.15.4 makes one from the sender's address and a
//! frame counter that never goes back.

use aes_gcm::aes::Aes128;
use aes_gcm::aes::cipher::{BlockCipherEncrypt, KeyInit};
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

pub use crate::aead::Unauthentic;

pub const NONCE_LEN: usize = 13;
pub const KEY_LEN: usize = 16;

/// AES-128-CCM with a two-byte length field.
#[derive(Clone)]
pub struct Aes128Ccm(Aes128);

impl Aes128Ccm {
    pub fn new(key: &[u8; KEY_LEN]) -> Self {
        Aes128Ccm(Aes128::new(key.into()))
    }

    fn encrypt(&self, block: &mut [u8; 16]) {
        let mut b = aes_gcm::aes::Block::from(*block);
        self.0.encrypt_block(&mut b);
        block.copy_from_slice(&b);
    }

    /// The CBC-MAC of the additional data and the message, `tag_len` bytes of it.
    fn mac(&self, nonce: &[u8; NONCE_LEN], aad: &[u8], message: &[u8], tag_len: usize) -> [u8; 16] {
        let mut x = [0u8; 16];
        x[0] = (u8::from(!aad.is_empty()) << 6) | ((((tag_len.max(2) - 2) / 2) as u8) << 3) | 1;
        x[1..14].copy_from_slice(nonce);
        x[14..].copy_from_slice(&(message.len() as u16).to_be_bytes());
        self.encrypt(&mut x);
        let absorb = |x: &mut [u8; 16], data: &[u8], first: &[u8]| {
            // `first` goes before `data` in the same run of blocks: the additional data's length.
            let mut block = [0u8; 16];
            let mut fill = 0;
            for &byte in first.iter().chain(data) {
                block[fill] = byte;
                fill += 1;
                if fill == 16 {
                    x.iter_mut().zip(&block).for_each(|(a, b)| *a ^= b);
                    self.encrypt(x);
                    block = [0; 16];
                    fill = 0;
                }
            }
            if fill > 0 {
                x.iter_mut().zip(&block).for_each(|(a, b)| *a ^= b);
                self.encrypt(x);
            }
        };
        if !aad.is_empty() {
            absorb(&mut x, aad, &(aad.len() as u16).to_be_bytes());
        }
        absorb(&mut x, message, &[]);
        x
    }

    /// Runs the counter mode over `data`, from counter 1, and returns block 0's keystream.
    fn ctr(&self, nonce: &[u8; NONCE_LEN], data: &mut [u8]) -> [u8; 16] {
        let mut a = [0u8; 16];
        a[0] = 1;
        a[1..14].copy_from_slice(nonce);
        let mut s0 = a;
        self.encrypt(&mut s0);
        for (index, chunk) in data.chunks_mut(16).enumerate() {
            let mut s = a;
            s[14..].copy_from_slice(&(index as u16 + 1).to_be_bytes());
            self.encrypt(&mut s);
            chunk.iter_mut().zip(&s).for_each(|(d, k)| *d ^= k);
        }
        s0
    }

    /// Encrypts `data` in place and writes its tag, of `tag.len()` bytes, 4, 8 or 16, into `tag`. CCM*'s
    /// zero-length tag is encryption alone.
    pub fn seal(&self, nonce: &[u8; NONCE_LEN], aad: &[u8], data: &mut [u8], tag: &mut [u8]) {
        assert!(matches!(tag.len(), 0 | 4 | 6 | 8 | 10 | 12 | 14 | 16) && data.len() < 0x1_0000 && aad.len() < 0xff00);
        let t = (!tag.is_empty()).then(|| self.mac(nonce, aad, data, tag.len()));
        let s0 = self.ctr(nonce, data);
        if let Some(t) = t {
            tag.iter_mut()
                .zip(t.iter().zip(&s0))
                .for_each(|(out, (t, s))| *out = t ^ s);
        }
    }

    /// Decrypts `data` in place if `tag` is right for it and `aad`, and otherwise zeroes it.
    pub fn open(&self, nonce: &[u8; NONCE_LEN], aad: &[u8], data: &mut [u8], tag: &[u8]) -> Result<(), Unauthentic> {
        if !matches!(tag.len(), 0 | 4 | 6 | 8 | 10 | 12 | 14 | 16) || data.len() >= 0x1_0000 || aad.len() >= 0xff00 {
            data.zeroize();
            return Err(Unauthentic);
        }
        let s0 = self.ctr(nonce, data);
        if tag.is_empty() {
            return Ok(());
        }
        let t = self.mac(nonce, aad, data, tag.len());
        let mut want = [0u8; 16];
        want.iter_mut()
            .zip(t.iter().zip(&s0))
            .for_each(|(out, (t, s))| *out = t ^ s);
        if bool::from(want[..tag.len()].ct_eq(tag)) {
            Ok(())
        } else {
            data.zeroize();
            Err(Unauthentic)
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::testutil::hex_vec as hex;
    use std::vec::Vec;

    // pyca/cryptography's AESCCM, which is OpenSSL's: key 40..4f, nonce a0..ac, additional data byte i
    // 3i+1, message byte i 5i+7, each ciphertext with its tag after it.
    const VECTORS: [(usize, usize, usize, &str); 5] = [
        (4, 0, 5, "2d222701d57cbc5af3"),
        (
            4,
            37,
            40,
            "2d222701d53b0d243ccc95d8fa5881a375d10818c0348531e12b3d7dda7d96a8b976c8a4d38b08e95fea57de",
        ),
        (8, 20, 0, "99010e85fa2e4b2c"),
        (
            16,
            60,
            33,
            "2d222701d53b0d243ccc95d8fa5881a375d10818c0348531e12b3d7dda7d96a8b9dba45191b4eb56af90260b598980c03b",
        ),
        (4, 300, 17, "2d222701d53b0d243ccc95d8fa5881a37571c2a114"),
    ];

    /// IEEE 802.15.4-2006's Annex C: C.2.1, a beacon authenticated with MIC-64, and C.2.3, a command frame
    /// encrypted and authenticated with ENC-MIC-64, as OpenThread's test_aes.cpp has them.
    #[test]
    fn as_802_15_4s_annex_c_has_it() {
        let key: [u8; 16] = core::array::from_fn(|i| 0xc0 + i as u8);
        let ccm = Aes128Ccm::new(&key);
        let nonce = hex("acde4800000000010000000502").try_into().unwrap();
        let aad = hex("08d0842143010000000048deac020500000055cf000051525354");
        let mut tag = [0; 8];
        ccm.seal(&nonce, &aad, &mut [], &mut tag);
        assert_eq!(tag[..], hex("223bc1ec841ab553")[..]);

        let nonce = hex("acde4800000000010000000506").try_into().unwrap();
        let aad = hex("2bdc842143020000000048deacffff010000000048deac0605000000");
        assert_eq!(aad.len(), 28);
        let aad = [&aad[..], &[0x01]].concat();
        let mut data = [0xce];
        ccm.seal(&nonce, &aad, &mut data, &mut tag);
        assert_eq!(data, [0xd8]);
        assert_eq!(tag[..], hex("4fde529061f9c6f1")[..]);
        ccm.open(&nonce, &aad, &mut data, &tag).unwrap();
        assert_eq!(data, [0xce]);
    }

    #[test]
    fn as_openssl_has_it() {
        let key: [u8; 16] = core::array::from_fn(|i| 0x40 + i as u8);
        let nonce: [u8; 13] = core::array::from_fn(|i| 0xa0 + i as u8);
        let ccm = Aes128Ccm::new(&key);
        for (m, alen, plen, want) in VECTORS {
            let aad: Vec<u8> = (0..alen).map(|i| (i * 3 + 1) as u8).collect();
            let plain: Vec<u8> = (0..plen).map(|i| (i * 5 + 7) as u8).collect();
            let mut data = plain.clone();
            let mut tag = std::vec![0; m];
            ccm.seal(&nonce, &aad, &mut data, &mut tag);
            data.extend_from_slice(&tag);
            assert_eq!(data, hex(want), "M={m} a={alen} m={plen}");
            let mut back = data[..plen].to_vec();
            ccm.open(&nonce, &aad, &mut back, &tag).unwrap();
            assert_eq!(back, plain);
            // Any bit of the tag, the data, the additional data or the nonce changed, and it's refused.
            let mut bad = tag.clone();
            bad[0] ^= 1;
            assert_eq!(
                ccm.open(&nonce, &aad, &mut data[..plen].to_vec(), &bad),
                Err(Unauthentic)
            );
            if plen > 0 {
                let mut c = data[..plen].to_vec();
                c[plen - 1] ^= 0x80;
                assert_eq!(ccm.open(&nonce, &aad, &mut c, &tag), Err(Unauthentic));
                assert!(c.iter().all(|&b| b == 0));
            }
            if alen > 0 {
                let mut a = aad.clone();
                a[alen / 2] ^= 4;
                assert_eq!(ccm.open(&nonce, &a, &mut data[..plen].to_vec(), &tag), Err(Unauthentic));
            }
            let mut n = nonce;
            n[12] ^= 1;
            assert_eq!(ccm.open(&n, &aad, &mut data[..plen].to_vec(), &tag), Err(Unauthentic));
        }
    }
}
