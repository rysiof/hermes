//! PSA's secure services from a kernel in Non-secure state: a key made and used in the Secure
//! image, which never gives it out, items in Internal Trusted and Protected Storage, random bytes,
//! and an attestation token. Only on `qemu_cortex_m33_ns`, which has a Secure image beside it.
//! See docs/DESIGN.md §7.40.
//!
//!     bazel run //samples/psa:psa_qemu_cortex_m33_ns
#![no_std]
#![no_main]

use hermes::psa::crypto::*;
use hermes::psa::initial_attestation;
use hermes::psa::{KeyAttributes, alg, its, key_type, lifetime, ps, usage};
use hermes::{ExitCode, print, println};

fn hex(bytes: &[u8]) {
    for byte in bytes {
        print!("{byte:02x}");
    }
    println!();
}

fn entry() {
    println!("Hermes PSA sample, in Non-secure state");
    let attributes = KeyAttributes {
        key_type: key_type::ECC_KEY_PAIR_SECP_R1,
        bits: 256,
        lifetime: lifetime::VOLATILE,
        usage: usage::SIGN_MESSAGE | usage::VERIFY_MESSAGE,
        alg: alg::ECDSA_SHA_256,
        id: 0,
    };
    let key = generate_key(&attributes).expect("a key");
    println!("key {key:#x}: P-256, made in the Secure image");

    let message = b"signed where the key is";
    let mut signature = [0; 64];
    let n = sign_message(key, alg::ECDSA_SHA_256, message, &mut signature).expect("a signature");
    println!(
        "signed {} bytes: a {n} byte signature, which the Secure image verifies: {:?}",
        message.len(),
        verify_message(key, alg::ECDSA_SHA_256, message, &signature)
    );
    let mut public = [0; 65];
    export_public_key(key, &mut public).expect("its public half");
    print!("public key: ");
    hex(&public[..9]);
    let here = hermes_crypto::p256::verify_sha256(&public, message, &signature, hermes_crypto::p256::Encoding::Fixed);
    println!("verified here, with the public key alone: {here:?}");
    let mut secret = [0; 32];
    println!("the key itself: {:?}", export_key(key, &mut secret));
    destroy_key(key).expect("gone");

    its::set(1, b"kept in Secure RAM", 0).expect("stored");
    let mut out = [0; 32];
    let n = its::get(1, 0, &mut out).expect("read");
    println!("ITS: {:?}", core::str::from_utf8(&out[..n]).unwrap());
    ps::set(2, b"kept encrypted", 0).expect("stored");
    let n = ps::get(2, 0, &mut out).expect("read");
    println!("PS: {:?}", core::str::from_utf8(&out[..n]).unwrap());
    its::remove(1).unwrap();
    ps::remove(2).unwrap();

    let mut random = [0; 16];
    generate_random(&mut random).expect("random");
    print!("random: ");
    hex(&random);

    let mut challenge = [0; 32];
    generate_random(&mut challenge).unwrap();
    let mut token = [0; 768];
    let n = initial_attestation::get_token(&challenge, &mut token).expect("a token");
    print!("attestation token, {n} bytes, COSE_Sign1: ");
    hex(&token[..12]);
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
