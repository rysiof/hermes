//! PSA Crypto from Non-secure state: keys used by their IDs, whose secrets never come out, each
//! signature and ciphertext checked here by kernel/crypto's own code against the key's public half
//! or the same key, and buffers the caller couldn't use itself refused before the Secure image
//! touches them. See docs/DESIGN.md §7.40.
#![no_std]
#![no_main]

use hermes::psa::crypto::*;
use hermes::psa::{IoVec, KeyAttributes, Service, Status, alg, crypto_fn, key_type, lifetime, usage};
use hermes_crypto::aead::{Aead, Aes256Gcm};
use hermes_crypto::kat::vectors;

const SECURE_ALIAS: usize = 1 << 28;
const ITS: usize = hermes_dt::labels::tfm_its_partition::REG_ADDR;
const PS: usize = hermes_dt::labels::tfm_ps_partition::REG_ADDR;
const SECURE_SRAM: usize = hermes_dt::labels::secure_sram::REG_ADDR;
const SECURE_FLASH: usize = hermes_dt::labels::secure_flash::REG_ADDR;
const RAM_END: usize = hermes_dt::chosen::sram::REG_ADDR + hermes_dt::chosen::sram::REG_SIZE;

fn attributes(key_type: u16, usage: u32, alg: u32) -> KeyAttributes {
    KeyAttributes {
        key_type,
        bits: 0,
        lifetime: lifetime::VOLATILE,
        usage,
        alg,
        id: 0,
    }
}

fn p256(usage: u32) -> KeyAttributes {
    attributes(key_type::ECC_KEY_PAIR_SECP_R1, usage, alg::DETERMINISTIC_ECDSA_SHA_256)
}

fn ed25519(usage: u32) -> KeyAttributes {
    attributes(key_type::ECC_KEY_PAIR_TWISTED_EDWARDS, usage, alg::PURE_EDDSA)
}

/// Random bytes into `len` bytes at `address`, as raw a call as there is.
fn random_into(address: usize, len: usize) -> Status {
    let mut outs = [IoVec {
        base: address as u32,
        len: len as u32,
    }];
    hermes::psa::call_vectors(Service::Crypto, crypto_fn::GENERATE_RANDOM, &[], &mut outs)
}

hermes::ktest! {
    fn the_secure_image_speaks_this_abi() {
        hermes::tz::check_version().unwrap();
    }

    fn an_imported_key_signs_as_rfc_6979_says_and_its_secret_never_comes_out() {
        let key = import_key(&p256(usage::SIGN_MESSAGE | usage::VERIFY_MESSAGE), vectors::RFC6979_P256_SECRET).unwrap();
        let mut signature = [0; 64];
        for (message, expected) in vectors::RFC6979_P256 {
            assert_eq!(sign_message(key, alg::DETERMINISTIC_ECDSA_SHA_256, message, &mut signature), Ok(64));
            assert_eq!(&signature[..], expected);
            assert_eq!(verify_message(key, alg::DETERMINISTIC_ECDSA_SHA_256, message, expected), Ok(()));
        }
        let mut changed = signature;
        changed[5] ^= 1;
        assert_eq!(
            verify_message(key, alg::DETERMINISTIC_ECDSA_SHA_256, vectors::RFC6979_P256[1].0, &changed),
            Err(Status::INVALID_SIGNATURE)
        );
        let mut out = [0; 128];
        assert_eq!(export_key(key, &mut out), Err(Status::NOT_PERMITTED));
        assert_eq!(out, [0; 128], "something of the key came out");
        assert_eq!(export_public_key(key, &mut out), Ok(65));
        assert_eq!(&out[..65], vectors::RFC6979_P256_PUBLIC);
        // Its policy is its usage and its one algorithm.
        let digest = hermes_crypto::hash::sha256(b"sample");
        assert_eq!(sign_hash(key, alg::DETERMINISTIC_ECDSA_SHA_256, &digest, &mut signature), Err(Status::NOT_PERMITTED));
        assert_eq!(sign_message(key, alg::PURE_EDDSA, b"sample", &mut signature), Err(Status::NOT_PERMITTED));
        let attributes = get_key_attributes(key).unwrap();
        assert_eq!((attributes.id, attributes.bits, attributes.lifetime), (key, 256, lifetime::VOLATILE));
        destroy_key(key).unwrap();
        assert_eq!(sign_message(key, alg::DETERMINISTIC_ECDSA_SHA_256, b"sample", &mut signature), Err(Status::INVALID_HANDLE));
        assert_eq!(destroy_key(key), Err(Status::INVALID_HANDLE));
    }

    fn no_key_with_a_secret_can_be_made_exportable() {
        let aes = attributes(key_type::AES, usage::ENCRYPT | usage::EXPORT, alg::GCM);
        for attributes in [p256(usage::SIGN_MESSAGE | usage::EXPORT), ed25519(usage::EXPORT), aes] {
            assert_eq!(import_key(&attributes, &[7; 32]), Err(Status::NOT_PERMITTED));
            assert_eq!(generate_key(&attributes), Err(Status::NOT_PERMITTED));
        }
    }

    fn generated_keys_sign_and_only_their_public_halves_come_out() {
        let first = generate_key(&p256(usage::SIGN_MESSAGE | usage::SIGN_HASH)).unwrap();
        let second = generate_key(&p256(usage::SIGN_MESSAGE)).unwrap();
        let (mut a, mut b) = ([0; 65], [0; 65]);
        export_public_key(first, &mut a).unwrap();
        export_public_key(second, &mut b).unwrap();
        assert_ne!(a, b, "two generated keys are the same");
        let mut signature = [0; 64];
        sign_message(first, alg::DETERMINISTIC_ECDSA_SHA_256, b"by the first", &mut signature).unwrap();
        let fixed = hermes_crypto::p256::Encoding::Fixed;
        hermes_crypto::p256::verify_sha256(&a, b"by the first", &signature, fixed).unwrap();
        assert!(hermes_crypto::p256::verify_sha256(&b, b"by the first", &signature, fixed).is_err());
        let digest = hermes_crypto::hash::sha256(b"hashed here");
        sign_hash(first, alg::DETERMINISTIC_ECDSA_SHA_256, &digest, &mut signature).unwrap();
        hermes_crypto::p256::verify_sha256(&a, b"hashed here", &signature, fixed).unwrap();
        let mut out = [0; 64];
        assert_eq!(export_key(first, &mut out), Err(Status::NOT_PERMITTED));

        let edwards = generate_key(&ed25519(usage::SIGN_MESSAGE)).unwrap();
        let mut public = [0; 32];
        assert_eq!(export_public_key(edwards, &mut public), Ok(32));
        sign_message(edwards, alg::PURE_EDDSA, b"by ed25519", &mut signature).unwrap();
        hermes_crypto::ed25519::verify(&public, b"by ed25519", &signature).unwrap();
        assert_eq!(export_key(edwards, &mut out), Err(Status::NOT_PERMITTED));
        for key in [first, second, edwards] {
            destroy_key(key).unwrap();
        }
    }

    fn ed25519_signs_as_rfc_8032_says() {
        for case in &vectors::RFC8032[..3] {
            let key = import_key(&ed25519(usage::SIGN_MESSAGE | usage::VERIFY_MESSAGE), case.secret).unwrap();
            let mut signature = [0; 64];
            sign_message(key, alg::PURE_EDDSA, case.message, &mut signature).unwrap();
            assert_eq!(&signature[..], case.signature);
            verify_message(key, alg::PURE_EDDSA, case.message, case.signature).unwrap();
            let mut public = [0; 32];
            export_public_key(key, &mut public).unwrap();
            assert_eq!(&public[..], case.public);
            destroy_key(key).unwrap();
        }
    }

    fn a_public_key_verifies_and_may_be_exported() {
        let attributes = attributes(key_type::ECC_PUBLIC_KEY_SECP_R1, usage::VERIFY_MESSAGE, alg::ECDSA_SHA_256);
        let key = import_key(&attributes, vectors::RFC6979_P256_PUBLIC).unwrap();
        let (message, signature) = vectors::RFC6979_P256[0];
        verify_message(key, alg::ECDSA_SHA_256, message, signature).unwrap();
        verify_message(key, alg::DETERMINISTIC_ECDSA_SHA_256, message, signature).unwrap();
        let mut out = [0; 65];
        assert_eq!(export_key(key, &mut out), Ok(65));
        assert_eq!(&out[..], vectors::RFC6979_P256_PUBLIC);
        let mut signature = [0; 64];
        assert_eq!(sign_message(key, alg::ECDSA_SHA_256, message, &mut signature), Err(Status::NOT_PERMITTED));
        let mut off_curve = [0; 65];
        off_curve.copy_from_slice(vectors::RFC6979_P256_PUBLIC);
        off_curve[40] ^= 1;
        assert_eq!(import_key(&attributes, &off_curve), Err(Status::INVALID_ARGUMENT));
        destroy_key(key).unwrap();
    }

    fn aead_seals_as_kernel_crypto_does_and_refuses_what_was_changed() {
        let secret = [0x42; 32];
        let key = import_key(&attributes(key_type::AES, usage::ENCRYPT | usage::DECRYPT, alg::GCM), &secret).unwrap();
        let nonce = [9; 12];
        let mut sealed = [0; 64];
        let n = aead_encrypt(key, alg::GCM, &nonce, b"header", b"the plaintext", &mut sealed).unwrap();
        assert_eq!(n, 13 + 16);
        let mut here = *b"the plaintext";
        let tag = Aes256Gcm::new(&secret).seal(&nonce, b"header", &mut here);
        assert_eq!(&sealed[..13], &here);
        assert_eq!(&sealed[13..n], &tag);
        let mut plain = [0; 64];
        assert_eq!(aead_decrypt(key, alg::GCM, &nonce, b"header", &sealed[..n], &mut plain), Ok(13));
        assert_eq!(&plain[..13], b"the plaintext");
        for at in [0, 12, 13, 28] {
            sealed[at] ^= 1;
            assert_eq!(aead_decrypt(key, alg::GCM, &nonce, b"header", &sealed[..n], &mut plain), Err(Status::INVALID_SIGNATURE));
            sealed[at] ^= 1;
        }
        assert_eq!(aead_decrypt(key, alg::GCM, &nonce, b"headex", &sealed[..n], &mut plain), Err(Status::INVALID_SIGNATURE));
        destroy_key(key).unwrap();

        let chacha = attributes(key_type::CHACHA20, usage::ENCRYPT | usage::DECRYPT, alg::CHACHA20_POLY1305);
        let key = generate_key(&chacha).unwrap();
        let n = aead_encrypt(key, alg::CHACHA20_POLY1305, &nonce, b"", b"chacha", &mut sealed).unwrap();
        assert_eq!(aead_decrypt(key, alg::CHACHA20_POLY1305, &nonce, b"", &sealed[..n], &mut plain), Ok(6));
        assert_eq!(&plain[..6], b"chacha");
        let mut out = [0; 32];
        assert_eq!(export_key(key, &mut out), Err(Status::NOT_PERMITTED));
        destroy_key(key).unwrap();
    }

    fn hashes_are_fips_180s() {
        let mut out = [0; 64];
        assert_eq!(hash_compute(alg::SHA_256, b"abc", &mut out), Ok(32));
        assert_eq!(&out[..32], &hermes_crypto::hash::sha256(b"abc"));
        assert_eq!(&out[..4], &[0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(hash_compute(alg::SHA_512, b"abc", &mut out), Ok(64));
        assert_eq!(&out[..4], &[0xdd, 0xaf, 0x35, 0xa1]);
        assert_eq!(hash_compute(alg::SHA_256, b"abc", &mut out[..31]), Err(Status::BUFFER_TOO_SMALL));
    }

    fn random_is_random() {
        let (mut a, mut b) = ([0; 32], [0; 32]);
        generate_random(&mut a).unwrap();
        generate_random(&mut b).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, [0; 32]);
        let mut long = [0; 2500];
        generate_random(&mut long).unwrap();
        assert!(long[2400..].iter().any(|&byte| byte != 0));
    }

    fn the_arrays_of_buffers_are_checked_too() {
        // An ITS item whose bytes are a good `IoVec`, so that if the array's address weren't checked,
        // the Secure image would fill the buffer and write its length back into ITS.
        let mut fine = [0u8; 16];
        let vector = IoVec { base: fine.as_mut_ptr() as u32, len: 16 };
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&vector.base.to_le_bytes());
        bytes[4..].copy_from_slice(&vector.len.to_le_bytes());
        hermes::psa::its::set(0x1000, &bytes, 0).unwrap();
        let inside_its = ITS + hermes_psa::its::data_offset(0);
        let control = hermes_psa::abi::Control { service: Service::Crypto as u8, function: crypto_fn::GENERATE_RANDOM, ins: 0, outs: 1 };
        for array in [inside_its, inside_its & !SECURE_ALIAS] {
            let answer = hermes::tz::call(hermes::tz::Call::Psa, control.to_word(), 0, array as u32).unwrap();
            assert_eq!(Status::from_answer(answer), Status::PROGRAMMER_ERROR, "an array at {array:#x}");
        }
        assert_eq!(fine, [0; 16], "the Secure image filled a buffer an array in ITS named");
        let mut out = [0; 8];
        assert_eq!(hermes::psa::its::get(0x1000, 0, &mut out), Ok(8));
        assert_eq!(out, bytes, "the Secure image wrote into ITS for the caller");
        hermes::psa::its::remove(0x1000).unwrap();
    }

    fn buffers_the_caller_could_not_use_itself_are_refused() {
        // Written to: the ITS, Secure RAM and the Secure image's code, at either alias; the end of
        // the Non-secure RAM; and Protected Storage's medium, which only the services use.
        for (address, len) in [
            (ITS, 32),
            (ITS & !SECURE_ALIAS, 32),
            (SECURE_SRAM, 32),
            (SECURE_SRAM & !SECURE_ALIAS, 32),
            (SECURE_FLASH & !SECURE_ALIAS, 32),
            (RAM_END - 16, 32),
            (PS, 32),
        ] {
            assert_eq!(random_into(address, len), Status::PROGRAMMER_ERROR, "{address:#x}+{len}");
        }
        let mut fine = [0u8; 32];
        assert_eq!(random_into(fine.as_mut_ptr() as usize, 32), Status::SUCCESS);
        // Read from: a key imported from the ITS would be the ITS's bytes, to sign with.
        let attributes = p256(usage::SIGN_MESSAGE).to_bytes();
        let ins = [
            IoVec { base: attributes.as_ptr() as u32, len: attributes.len() as u32 },
            IoVec { base: ITS as u32, len: 32 },
        ];
        let mut id = [0u8; 4];
        let mut outs = [IoVec { base: id.as_mut_ptr() as u32, len: 4 }];
        assert_eq!(hermes::psa::call_vectors(Service::Crypto, crypto_fn::IMPORT_KEY, &ins, &mut outs), Status::PROGRAMMER_ERROR);
        // The arrays of buffers themselves.
        let control = hermes_psa::abi::Control { service: Service::Crypto as u8, function: crypto_fn::GENERATE_RANDOM, ins: 0, outs: 1 };
        let answer = hermes::tz::call(hermes::tz::Call::Psa, control.to_word(), 0, SECURE_SRAM as u32).unwrap();
        assert_eq!(Status::from_answer(answer), Status::PROGRAMMER_ERROR);
        // Malformed calls.
        assert_eq!(hermes::psa::call_vectors(Service::Crypto, crypto_fn::GENERATE_RANDOM, &[], &mut []), Status::PROGRAMMER_ERROR);
        let control = hermes_psa::abi::Control { service: 9, function: 1, ins: 0, outs: 0 };
        let answer = hermes::tz::call(hermes::tz::Call::Psa, control.to_word(), 0, 0).unwrap();
        assert_eq!(Status::from_answer(answer), Status::CONNECTION_REFUSED);
    }
}

hermes::ktest_main!("psa_crypto");
