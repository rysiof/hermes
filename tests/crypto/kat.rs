//! The published answers for every primitive, in an image, on every board: SPARC is big-endian, Cortex-M0
//! and RV32E have no atomic read-modify-write, and dalek's arithmetic is 32-bit or 64-bit by target. Each
//! case also says how long its main operation takes there, which on QEMU is only a rough guide. Boards with
//! 16 KiB of RAM leave out Ed25519 and P-256, which need about 10 KiB of stack each.
#![no_std]
#![no_main]

use hermes::crypto::{aead, hash, x25519};
use hermes::println;
use hermes_crypto::kat;

/// Runs `operation` and says how long it took, by `hermes::timing`, and by the clock for what's long.
fn timed(what: &str, operation: impl FnOnce()) {
    let millis = hermes::time::uptime_millis();
    let watch = hermes::timing::Stopwatch::start();
    operation();
    let nanoseconds = watch.nanoseconds();
    let millis = hermes::time::uptime_millis() - millis;
    println!(
        "crypto: {what} took {} us ({millis} ms by the clock)",
        nanoseconds / 1000
    );
    stack_so_far(what);
}

/// The most of the stack used so far, for choosing stack sizes on small boards.
fn stack_so_far(what: &str) {
    #[cfg(CONFIG_INIT_STACKS)]
    if let Some(unused) = hermes::thread::stack_unused(hermes::thread::current()) {
        println!(
            "crypto: after {what}, {} bytes of stack used",
            hermes_config::MAIN_STACK_SIZE as usize - unused
        );
    }
    let _ = what;
}

hermes::ktest! {
    fn sha2_is_fips_180_4() {
        kat::sha2().unwrap();
        timed("SHA-256 of 4 KiB", || {
            let data = [0x5a; 4096];
            core::hint::black_box(hash::sha256(&data));
        });
    }

    fn hmac_is_rfc_4231() {
        kat::hmac().unwrap();
    }

    fn hkdf_is_rfc_5869() {
        kat::hkdf().unwrap();
    }

    fn aeads_are_rfc_8439_and_nist() {
        kat::aead().unwrap();
        let mut data = [0x5a; 1024];
        timed("AES-128-GCM of 1 KiB", || {
            core::hint::black_box(aead::Aead::seal(&aead::Aes128Gcm::new(&[1; 16]), &[2; 12], b"", &mut data));
        });
        timed("ChaCha20-Poly1305 of 1 KiB", || {
            core::hint::black_box(aead::Aead::seal(&aead::ChaCha20Poly1305::new(&[1; 32]), &[2; 12], b"", &mut data));
        });
    }

    fn x25519_is_rfc_7748() {
        kat::x25519().unwrap();
        stack_so_far("the X25519 answers");
        timed("X25519", || {
            core::hint::black_box(x25519::x25519([7; 32], x25519::BASEPOINT));
        });
    }

    fn hmac_drbg_is_nist() {
        kat::drbg().unwrap();
        stack_so_far("HMAC-DRBG");
    }
}

// Each of these takes about 10 KiB of stack on a 32-bit target, more than 16 KiB of RAM leaves.
#[cfg(not(CONFIG_SMALL_RAM))]
hermes::ktest! {
    fn ed25519_is_rfc_8032() {
        kat::ed25519().unwrap();
        stack_so_far("the Ed25519 answers");
        let key = hermes::crypto::ed25519::SigningKey::from_seed(&[3; 32]);
        let mut signature = [0; 64];
        timed("Ed25519 sign", || signature = key.sign(b"message"));
        timed("Ed25519 verify", || hermes::crypto::ed25519::verify(&key.public_key(), b"message", &signature).unwrap());
    }

    fn p256_is_rfc_6979() {
        kat::p256().unwrap();
        stack_so_far("the P-256 answers");
        let (message, signature) = kat::vectors::RFC6979_P256[0];
        timed("P-256 verify", || {
            use hermes::crypto::p256;
            p256::verify_sha256(kat::vectors::RFC6979_P256_PUBLIC, message, signature, p256::Encoding::Fixed).unwrap()
        });
    }
}

hermes::ktest_main!("crypto_kat");
