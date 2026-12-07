//! AES-128 in CCM mode, RFC 3610: with IEEE 802.15.4's 13-byte nonce, so a two-byte length, and its
//! CCM*'s tags of 4, 8 or 16 bytes, what 802.15.4's frame security and Thread's MLE use (docs/DESIGN.md
//! §7.50); and with any other nonce RFC 3610 allows, of 7 to 13 bytes, such as TLS's 12 (RFC 6655), whose
//! length field is then three bytes. Held to NIST SP 800-38C's examples and to OpenSSL's CCM through
//! pyca/cryptography's `AESCCM`.
//!
//! A nonce must never be used twice with the same key: 802.15.4 makes one from the sender's address and a
//! frame counter that never goes back, and TLS from its record's sequence number.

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

    /// The CBC-MAC of the additional data and the message, `tag_len` bytes of it. The nonce's length says
    /// the length field's, `15 - nonce.len()` bytes.
    fn mac(&self, nonce: &[u8], aad: &[u8], message: &[u8], tag_len: usize) -> [u8; 16] {
        let width = 15 - nonce.len();
        let mut x = [0u8; 16];
        x[0] = (u8::from(!aad.is_empty()) << 6) | ((((tag_len.max(2) - 2) / 2) as u8) << 3) | (width as u8 - 1);
        x[1..1 + nonce.len()].copy_from_slice(nonce);
        x[16 - width..].copy_from_slice(&(message.len() as u64).to_be_bytes()[8 - width..]);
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
    fn ctr(&self, nonce: &[u8], data: &mut [u8]) -> [u8; 16] {
        let width = 15 - nonce.len();
        let mut a = [0u8; 16];
        a[0] = width as u8 - 1;
        a[1..1 + nonce.len()].copy_from_slice(nonce);
        let mut s0 = a;
        self.encrypt(&mut s0);
        for (index, chunk) in data.chunks_mut(16).enumerate() {
            let mut s = a;
            s[16 - width..].copy_from_slice(&(index as u64 + 1).to_be_bytes()[8 - width..]);
            self.encrypt(&mut s);
            chunk.iter_mut().zip(&s).for_each(|(d, k)| *d ^= k);
        }
        s0
    }

    /// Whether these lengths are ones CCM can take: a nonce of 7 to 13 bytes, a message its length field
    /// can count, additional data whose length fits in two bytes, and a tag CCM* allows.
    fn fits(nonce: &[u8], aad: &[u8], data: &[u8], tag: &[u8]) -> bool {
        (7..=13).contains(&nonce.len())
            && matches!(tag.len(), 0 | 4 | 6 | 8 | 10 | 12 | 14 | 16)
            && (data.len() as u64) < 1u64 << (8 * (15 - nonce.len()).min(7))
            && aad.len() < 0xff00
    }

    /// Encrypts `data` in place and writes its tag, of `tag.len()` bytes, 4, 8 or 16, into `tag`. CCM*'s
    /// zero-length tag is encryption alone.
    pub fn seal(&self, nonce: &[u8; NONCE_LEN], aad: &[u8], data: &mut [u8], tag: &mut [u8]) {
        self.seal_with(nonce, aad, data, tag);
    }

    /// The same with a nonce of any length from 7 to 13 bytes, such as TLS's 12.
    pub fn seal_with(&self, nonce: &[u8], aad: &[u8], data: &mut [u8], tag: &mut [u8]) {
        assert!(Self::fits(nonce, aad, data, tag));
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
        self.open_with(nonce, aad, data, tag)
    }

    /// The same with a nonce of any length from 7 to 13 bytes, such as TLS's 12.
    pub fn open_with(&self, nonce: &[u8], aad: &[u8], data: &mut [u8], tag: &[u8]) -> Result<(), Unauthentic> {
        if !Self::fits(nonce, aad, data, tag) {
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

    /// NIST SP 800-38C's Appendix C, examples 1 to 3: nonces of 7, 8 and 12 bytes, the last as TLS's.
    #[test]
    fn as_sp_800_38c_has_it() {
        let key: [u8; 16] = core::array::from_fn(|i| 0x40 + i as u8);
        let ccm = Aes128Ccm::new(&key);
        let nonce: Vec<u8> = (0x10..0x1c).collect();
        let aad: Vec<u8> = (0..20).collect();
        let plain: Vec<u8> = (0x20..0x38).collect();
        for (nonce_len, aad_len, plain_len, tag_len, want) in [
            (7, 8, 4, 4, "7162015b4dac255d"),
            (8, 16, 16, 6, "d2a1f0e051ea5f62081a7792073d593d1fc64fbfaccd"),
            (
                12,
                20,
                24,
                8,
                "e3b201a9f5b71a7a9b1ceaeccd97e70b6176aad9a4428aa5484392fbc1b09951",
            ),
        ] {
            let (nonce, aad) = (&nonce[..nonce_len], &aad[..aad_len]);
            let mut data = plain[..plain_len].to_vec();
            let mut tag = std::vec![0; tag_len];
            ccm.seal_with(nonce, aad, &mut data, &mut tag);
            assert_eq!([data.as_slice(), &tag].concat(), hex(want), "a nonce of {nonce_len}");
            ccm.open_with(nonce, aad, &mut data, &tag).unwrap();
            assert_eq!(data, plain[..plain_len]);
            tag[0] ^= 1;
            assert_eq!(ccm.open_with(nonce, aad, &mut data, &tag), Err(Unauthentic));
        }
        // A nonce CCM can't take is refused, not used.
        assert_eq!(ccm.open_with(&[0; 14], &[], &mut [0; 4], &[0; 8]), Err(Unauthentic));
        assert_eq!(ccm.open_with(&[0; 6], &[], &mut [0; 4], &[0; 8]), Err(Unauthentic));
    }

    /// TLS's 12-byte nonces with 8- and 16-byte tags, against OpenSSL: key 40..4f, nonce a0..ab, the
    /// additional data and message as in `as_openssl_has_it`.
    #[test]
    fn with_tls_nonces_as_openssl_has_it() {
        let key: [u8; 16] = core::array::from_fn(|i| 0x40 + i as u8);
        let nonce: [u8; 12] = core::array::from_fn(|i| 0xa0 + i as u8);
        let ccm = Aes128Ccm::new(&key);
        for (m, alen, plen, want) in [
            (8, 13, 0, "a2db4bc7a2081608"),
            (
                8,
                13,
                40,
                "ab204292bd1dee3e17006ee87d0ad704227cf3d0ea390efa08333a31312a9a0b80088a25f07921beaefdee0fc048b95d",
            ),
            (
                16,
                13,
                33,
                "ab204292bd1dee3e17006ee87d0ad704227cf3d0ea390efa08333a31312a9a0b80bc6da371be8b613266d583adfc11a0ec",
            ),
            (8, 0, 17, "ab204292bd1dee3e17006ee87d0ad70422fc8fb3a3b8c521fa"),
        ] {
            let aad: Vec<u8> = (0..alen).map(|i| (i * 3 + 1) as u8).collect();
            let plain: Vec<u8> = (0..plen).map(|i| (i * 5 + 7) as u8).collect();
            let mut data = plain.clone();
            let mut tag = std::vec![0; m];
            ccm.seal_with(&nonce, &aad, &mut data, &mut tag);
            assert_eq!([data.as_slice(), &tag].concat(), hex(want), "M={m} a={alen} m={plen}");
            ccm.open_with(&nonce, &aad, &mut data, &tag).unwrap();
            assert_eq!(data, plain);
        }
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
