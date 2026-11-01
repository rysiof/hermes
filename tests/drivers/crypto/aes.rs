//! QEMU's `virtio-crypto` with its built-in backend, which is a real AES, against the vectors of NIST's
//! SP 800-38A. Nothing here can pass but by those bytes coming back.
#![no_std]
#![no_main]

use hermes::crypto::{self, Algorithm, CryptoError, Direction};
use hermes_drivers::crypto::CryptoRef;

const KEY_128: [u8; 16] = [
    0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
];
const KEY_256: [u8; 32] = [
    0x60, 0x3d, 0xeb, 0x10, 0x15, 0xca, 0x71, 0xbe, 0x2b, 0x73, 0xae, 0xf0, 0x85, 0x7d, 0x77, 0x81, 0x1f, 0x35, 0x2c,
    0x07, 0x3b, 0x61, 0x08, 0xd7, 0x2d, 0x98, 0x10, 0xa3, 0x09, 0x14, 0xdf, 0xf4,
];
const PLAIN: [u8; 32] = [
    0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a, 0xae, 0x2d, 0x8a,
    0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf, 0x8e, 0x51,
];
const IV: [u8; 16] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
];
const OTHER_IV: [u8; 16] = [0xf0; 16];
const CBC_128: [u8; 32] = [
    0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9, 0x19, 0x7d, 0x50, 0x86, 0xcb,
    0x9b, 0x50, 0x72, 0x19, 0xee, 0x95, 0xdb, 0x11, 0x3a, 0x91, 0x76, 0x78, 0xb2,
];
const CBC_256: [u8; 32] = [
    0xf5, 0x8c, 0x4c, 0x04, 0xd6, 0xe5, 0xf1, 0xba, 0x77, 0x9e, 0xab, 0xfb, 0x5f, 0x7b, 0xfb, 0xd6, 0x9c, 0xfc, 0x4e,
    0x96, 0x7e, 0xdb, 0x80, 0x8d, 0x67, 0x9f, 0x77, 0x7b, 0xc6, 0x70, 0x2c, 0x7d,
];

fn engine() -> CryptoRef {
    crypto::get("crypto0").expect("it should have found it")
}

fn check(algorithm: Algorithm, key: &[u8], iv: &[u8], plain: &[u8], cipher: &[u8]) {
    let mut out = [0; 32];
    let encrypt = engine().begin_session(algorithm, Direction::Encrypt, key).unwrap();
    engine().run(&encrypt, iv, plain, &mut out[..plain.len()]).unwrap();
    assert_eq!(&out[..plain.len()], cipher);
    engine().end_session(encrypt).unwrap();
    let decrypt = engine().begin_session(algorithm, Direction::Decrypt, key).unwrap();
    engine().run(&decrypt, iv, cipher, &mut out[..plain.len()]).unwrap();
    assert_eq!(&out[..plain.len()], plain);
    engine().end_session(decrypt).unwrap();
}

hermes::ktest! {
    fn aes_128_cbc_is_as_nist_says() {
        check(Algorithm::AesCbc, &KEY_128, &IV, &PLAIN, &CBC_128);
    }

    fn aes_256_cbc_is_as_nist_says() {
        check(Algorithm::AesCbc, &KEY_256, &IV, &PLAIN, &CBC_256);
    }

    fn what_the_device_does_not_say_it_can_do_is_not_asked_of_it() {
        // QEMU's built-in backend only says AES in CBC mode.
        assert_eq!(engine().begin_session(Algorithm::AesEcb, Direction::Encrypt, &KEY_128), Err(CryptoError::NotSupported));
        assert_eq!(engine().begin_session(Algorithm::AesCtr, Direction::Encrypt, &KEY_128), Err(CryptoError::NotSupported));
    }

    fn two_sessions_are_each_their_own() {
        let first = engine().begin_session(Algorithm::AesCbc, Direction::Encrypt, &KEY_128).unwrap();
        let second = engine().begin_session(Algorithm::AesCbc, Direction::Encrypt, &KEY_256).unwrap();
        assert_ne!(first.id, second.id);
        let mut out = [0; 16];
        engine().run(&first, &IV, &PLAIN[..16], &mut out).unwrap();
        assert_eq!(out, CBC_128[..16]);
        engine().run(&second, &IV, &PLAIN[..16], &mut out).unwrap();
        assert_eq!(out, CBC_256[..16]);
        engine().end_session(first).unwrap();
        engine().end_session(second).unwrap();
    }

    fn the_same_iv_again_is_the_same_message_but_a_different_one_is_not() {
        let session = engine().begin_session(Algorithm::AesCbc, Direction::Encrypt, &KEY_128).unwrap();
        let mut one = [0; 16];
        let mut two = [0; 16];
        engine().run(&session, &IV, &PLAIN[..16], &mut one).unwrap();
        engine().run(&session, &IV, &PLAIN[..16], &mut two).unwrap();
        assert_eq!(one, two);
        engine().run(&session, &OTHER_IV, &PLAIN[..16], &mut two).unwrap();
        assert_ne!(one, two);
        engine().end_session(session).unwrap();
    }

    fn a_session_that_has_ended_is_refused_by_the_device() {
        let session = engine().begin_session(Algorithm::AesCbc, Direction::Encrypt, &KEY_128).unwrap();
        engine().end_session(session).unwrap();
        let mut out = [0; 16];
        assert_eq!(engine().run(&session, &IV, &PLAIN[..16], &mut out), Err(CryptoError::Device));
        assert_eq!(engine().end_session(session), Err(CryptoError::NoSession));
    }

    fn what_cannot_be_is_refused_before_it_gets_to_the_device() {
        assert_eq!(engine().begin_session(Algorithm::AesCbc, Direction::Encrypt, &[0; 15]), Err(CryptoError::InvalidKey));
        let session = engine().begin_session(Algorithm::AesCbc, Direction::Encrypt, &KEY_128).unwrap();
        let mut out = [0; 16];
        assert_eq!(engine().run(&session, &[0; 8], &PLAIN[..16], &mut out), Err(CryptoError::InvalidLength));
        assert_eq!(engine().run(&session, &IV, &PLAIN[..8], &mut out[..8]), Err(CryptoError::InvalidLength));
        assert_eq!(engine().run(&session, &IV, &PLAIN[..16], &mut out[..8]), Err(CryptoError::InvalidLength));
        let mut big = [0; 8192];
        let huge = [0; 8192];
        assert_eq!(engine().run(&session, &IV, &huge, &mut big), Err(CryptoError::TooLong));
        engine().end_session(session).unwrap();
    }

    fn the_most_it_handles_at_once_goes_through_and_comes_back() {
        let mut plain = [0u8; 4096];
        for (index, byte) in plain.iter_mut().enumerate() {
            *byte = index as u8;
        }
        let mut cipher = [0; 4096];
        let mut back = [0; 4096];
        let encrypt = engine().begin_session(Algorithm::AesCbc, Direction::Encrypt, &KEY_128).unwrap();
        let decrypt = engine().begin_session(Algorithm::AesCbc, Direction::Decrypt, &KEY_128).unwrap();
        engine().run(&encrypt, &IV, &plain, &mut cipher).unwrap();
        assert_ne!(plain, cipher);
        engine().run(&decrypt, &IV, &cipher, &mut back).unwrap();
        assert_eq!(plain, back);
        engine().end_session(encrypt).unwrap();
        engine().end_session(decrypt).unwrap();
    }
}

hermes::ktest_main!("crypto_aes");
