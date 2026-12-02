//! AES-128's block cipher alone, for what builds its own mode on it: Bluetooth LE's link layer, whose CCM has a
//! nonce and additional data of its own (`hermes_kcore::bluetooth::ccm`). RustCrypto's `aes`, its portable backend.

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};

/// One block encrypted under `key`, both most significant byte first.
pub fn encrypt_block(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let mut b = (*block).into();
    Aes128::new(&(*key).into()).encrypt_block(&mut b);
    b.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fips_197s_appendix_c1() {
        let key: [u8; 16] = core::array::from_fn(|i| i as u8);
        let block: [u8; 16] = core::array::from_fn(|i| (i as u8) * 0x11);
        assert_eq!(
            encrypt_block(&key, &block),
            [
                0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4, 0xc5, 0x5a
            ]
        );
    }
}
