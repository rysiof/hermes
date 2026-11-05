//! AES-CMAC (RFC 4493, NIST SP 800-38B) with a 128-bit key: what Bluetooth's SMP builds its pairing functions on.
//! The block cipher is RustCrypto's `aes`, with its portable backend.

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};

fn encrypt(cipher: &Aes128, block: &mut [u8; 16]) {
    let mut b = (*block).into();
    cipher.encrypt_block(&mut b);
    *block = b.into();
}

/// Doubling in GF(2^128), the subkeys' derivation.
fn double(block: &[u8; 16]) -> [u8; 16] {
    let value = u128::from_be_bytes(*block);
    let doubled = value << 1 ^ if value >> 127 == 1 { 0x87 } else { 0 };
    doubled.to_be_bytes()
}

/// The CMAC of `message` under `key`.
pub fn aes_cmac(key: &[u8; 16], message: &[u8]) -> [u8; 16] {
    let cipher = Aes128::new(&(*key).into());
    let mut l = [0u8; 16];
    encrypt(&cipher, &mut l);
    let k1 = double(&l);
    let k2 = double(&k1);
    // The last block is whole and xored with K1, or padded with a 1 and zeros and xored with K2.
    let blocks = message.len().div_ceil(16).max(1);
    let whole = !message.is_empty() && message.len().is_multiple_of(16);
    let mut x = [0u8; 16];
    for i in 0..blocks {
        let chunk = &message[i * 16..message.len().min(i * 16 + 16)];
        let mut block = [0u8; 16];
        block[..chunk.len()].copy_from_slice(chunk);
        if i + 1 == blocks {
            if whole {
                block.iter_mut().zip(k1).for_each(|(b, k)| *b ^= k);
            } else {
                block[chunk.len()] = 0x80;
                block.iter_mut().zip(k2).for_each(|(b, k)| *b ^= k);
            }
        }
        x.iter_mut().zip(block).for_each(|(a, b)| *a ^= b);
        encrypt(&cipher, &mut x);
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{hex, hex_vec};

    #[test]
    fn rfc_4493s_examples() {
        let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c");
        let m = hex_vec(concat!(
            "6bc1bee22e409f96e93d7e117393172a",
            "ae2d8a571e03ac9c9eb76fac45af8e51",
            "30c81c46a35ce411e5fbc1191a0a52ef",
            "f69f2445df4f9b17ad2b417be66c3710"
        ));
        assert_eq!(
            aes_cmac(&key, &[]).to_vec(),
            hex_vec("bb1d6929e95937287fa37d129b756746")
        );
        assert_eq!(
            aes_cmac(&key, &m[..16]).to_vec(),
            hex_vec("070a16b46b4d4144f79bdd9dd04a287c")
        );
        assert_eq!(
            aes_cmac(&key, &m[..40]).to_vec(),
            hex_vec("dfa66747de9ae63030ca32611497c827")
        );
        assert_eq!(aes_cmac(&key, &m).to_vec(), hex_vec("51f0bebf7e3b9d92fc49741779363cfe"));
    }
}
