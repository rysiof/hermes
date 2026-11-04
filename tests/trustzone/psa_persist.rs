//! What PSA keeps across a reset, really made, by the Non-secure kernel's `sys_reboot`: a
//! persistent key, still unreadable and still signing with the same public key, and items in both
//! stores, while a volatile key is gone. QEMU's own count of resets is the witness that the machine
//! reset, and the Secure image with it, which on the second boot finds its store and keeps it.
//! What survives is RAM's, as it is across a reset that keeps the power on: the AN505 has nothing
//! that keeps it without power. See docs/DESIGN.md §7.40.
#![no_std]
#![no_main]

use hermes::boot::{self, BootReason, retained_mem};
use hermes::psa::crypto::*;
use hermes::psa::{KeyAttributes, Status, alg, its, key_type, lifetime, ps, usage};
use hermes::{Arch, Cpu, ResetKind, test};

const CASES: usize = 6;
const PERSISTENT: u32 = 0x77;
const STAGE: usize = 0;
const VOLATILE_AT: usize = 4;
const PUBLIC_AT: usize = 8;

fn attributes(lifetime: u32, id: u32) -> KeyAttributes {
    KeyAttributes {
        key_type: key_type::ECC_KEY_PAIR_SECP_R1,
        bits: 256,
        lifetime,
        usage: usage::SIGN_MESSAGE | usage::VERIFY_MESSAGE,
        alg: alg::DETERMINISTIC_ECDSA_SHA_256,
        id,
    }
}

fn word(offset: usize) -> u32 {
    let mut bytes = [0; 4];
    retained_mem::read(offset, &mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}

fn entry() {
    match (boot::reason(), word(STAGE)) {
        (BootReason::PowerOn, 0) => first_boot(),
        (BootReason::SoftwareWarm, 1) => after_the_reset(),
        (reason, stage) => panic!("unexpected boot: {reason:?} at stage {stage}"),
    }
}

fn first_boot() {
    test::begin("psa_persist", CASES);
    test::case("a_fresh_machine_has_nothing_stored", || {
        assert_eq!(get_key_attributes(PERSISTENT), Err(Status::INVALID_HANDLE));
        let mut out = [0; 16];
        assert_eq!(its::get(0x50, 0, &mut out), Err(Status::DOES_NOT_EXIST));
        assert_eq!(ps::get(0x51, 0, &mut out), Err(Status::DOES_NOT_EXIST));
    });
    test::case("persistent_and_volatile_keys_and_items_are_made", || {
        assert_eq!(
            generate_key(&attributes(lifetime::PERSISTENT, PERSISTENT)),
            Ok(PERSISTENT)
        );
        assert_eq!(
            generate_key(&attributes(lifetime::PERSISTENT, PERSISTENT)),
            Err(Status::ALREADY_EXISTS)
        );
        let mut public = [0; 65];
        export_public_key(PERSISTENT, &mut public).unwrap();
        retained_mem::write(PUBLIC_AT, &public).unwrap();
        let volatile = generate_key(&attributes(lifetime::VOLATILE, 0)).unwrap();
        retained_mem::write(VOLATILE_AT, &volatile.to_le_bytes()).unwrap();
        its::set(0x50, b"kept in ITS", 0).unwrap();
        ps::set(0x51, b"kept in PS", 0).unwrap();
    });
    retained_mem::write(STAGE, &1u32.to_le_bytes()).unwrap();
    boot::sys_reboot(ResetKind::Warm);
}

fn after_the_reset() {
    test::resume();
    test::case("a_persistent_key_survives_a_reset_and_still_signs", || {
        let attributes = get_key_attributes(PERSISTENT).unwrap();
        assert_eq!((attributes.lifetime, attributes.id), (lifetime::PERSISTENT, PERSISTENT));
        let mut public = [0; 65];
        export_public_key(PERSISTENT, &mut public).unwrap();
        let mut before = [0; 65];
        retained_mem::read(PUBLIC_AT, &mut before).unwrap();
        assert_eq!(public, before, "the key isn't the one made before the reset");
        let mut signature = [0; 64];
        sign_message(PERSISTENT, alg::DETERMINISTIC_ECDSA_SHA_256, b"after", &mut signature).unwrap();
        hermes_crypto::p256::verify_sha256(&before, b"after", &signature, hermes_crypto::p256::Encoding::Fixed)
            .unwrap();
        let mut out = [0; 64];
        assert_eq!(export_key(PERSISTENT, &mut out), Err(Status::NOT_PERMITTED));
    });
    test::case("a_volatile_key_does_not", || {
        assert_eq!(get_key_attributes(word(VOLATILE_AT)), Err(Status::INVALID_HANDLE));
    });
    test::case("its_and_ps_items_survive_a_reset", || {
        let mut out = [0; 16];
        assert_eq!(its::get(0x50, 0, &mut out), Ok(11));
        assert_eq!(&out[..11], b"kept in ITS");
        assert_eq!(ps::get(0x51, 0, &mut out), Ok(10));
        assert_eq!(&out[..10], b"kept in PS");
    });
    test::case("what_survived_can_be_removed", || {
        destroy_key(PERSISTENT).unwrap();
        assert_eq!(get_key_attributes(PERSISTENT), Err(Status::INVALID_HANDLE));
        its::remove(0x50).unwrap();
        ps::remove(0x51).unwrap();
    });
    test::finish(CASES);
    hermes::console::drain();
    Cpu::exit(hermes::ExitCode::Success)
}

hermes::main!(entry);
