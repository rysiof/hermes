//! PSA's two stores from Non-secure state. Internal Trusted Storage keeps items as they are, in
//! memory this side can't reach: reading it faults, at either alias. Protected Storage keeps them
//! on memory this side can reach and change, so it's tried here as an attacker would: its medium
//! has nothing in the clear, any byte of a slot changed is refused, and an old copy of a slot put
//! back is refused as old. See docs/DESIGN.md §7.40.
#![no_std]
#![no_main]

use core::arch::asm;
use hermes::psa::{Status, its, ps, storage_flags};
use hermes::tz::{self, Fault, FaultKind};
use hermes_psa::ps::{DATA_AT, MAGIC, NONCE_AT, SLOT, TAG_AT, UID_AT};
use hermes_tz::abi::{bfsr, sfsr};

const SECURE_ALIAS: usize = 1 << 28;
const ITS: usize = hermes_dt::labels::tfm_its_partition::REG_ADDR;
const ITS_SIZE: usize = hermes_dt::labels::tfm_its_partition::REG_SIZE;
const MEDIUM: usize = hermes_dt::labels::tfm_ps_partition::REG_ADDR;
const MEDIUM_SIZE: usize = hermes_dt::labels::tfm_ps_partition::REG_SIZE;

/// One load, which the Secure image steps over if it faults.
fn load(address: usize) -> u32 {
    let value: u32;
    // SAFETY: a single load, which either reads or faults into the Secure image, which has been
    // told to expect it, or reads Protected Storage's medium, which is this side's.
    unsafe { asm!("ldr {v}, [{a}]", v = out(reg) value, a = in(reg) address, options(nostack, readonly)) };
    value
}

fn store(address: usize, value: u32) {
    // SAFETY: as for `load`.
    unsafe { asm!("str {v}, [{a}]", v = in(reg) value, a = in(reg) address, options(nostack)) };
}

fn fault_of(access: impl FnOnce()) -> Option<Fault> {
    tz::expect_fault();
    access();
    tz::last_fault().unwrap()
}

fn medium_byte(offset: usize) -> u8 {
    // SAFETY: Protected Storage's medium is Non-secure memory, which this side may read.
    unsafe { ((MEDIUM + offset) as *const u8).read_volatile() }
}

fn set_medium_byte(offset: usize, value: u8) {
    // SAFETY: and write, as an attacker would.
    unsafe { ((MEDIUM + offset) as *mut u8).write_volatile(value) }
}

/// Where the slot of `uid` is on the medium, by its header.
fn slot_of(uid: u64) -> usize {
    (0..MEDIUM_SIZE / SLOT)
        .map(|slot| slot * SLOT)
        .find(|&at| {
            let word = |o: usize| u32::from_le_bytes(core::array::from_fn(|i| medium_byte(at + o + i)));
            word(0) == MAGIC && (u64::from(word(UID_AT + 4)) << 32 | u64::from(word(UID_AT))) == uid
        })
        .expect("the item has a slot")
}

fn ps_reads(uid: u64) -> Result<usize, Status> {
    let mut out = [0; 64];
    ps::get(uid, 0, &mut out)
}

hermes::ktest! {
    fn its_items_round_trip() {
        its::set(1, b"internal", 0).unwrap();
        let mut out = [0; 16];
        assert_eq!(its::get(1, 0, &mut out), Ok(8));
        assert_eq!(&out[..8], b"internal");
        assert_eq!(its::get(1, 4, &mut out), Ok(4));
        assert_eq!(&out[..4], b"rnal");
        assert_eq!(its::get(1, 9, &mut out), Err(Status::INVALID_ARGUMENT));
        let info = its::get_info(1).unwrap();
        assert_eq!((info.size, info.flags), (8, 0));
        its::set(1, b"replaced", 0).unwrap();
        assert_eq!(its::get(1, 0, &mut out), Ok(8));
        assert_eq!(&out[..8], b"replaced");
        its::remove(1).unwrap();
        assert_eq!(its::get(1, 0, &mut out), Err(Status::DOES_NOT_EXIST));
        assert_eq!(its::remove(1), Err(Status::DOES_NOT_EXIST));
        assert_eq!(its::set(0, b"x", 0), Err(Status::INVALID_ARGUMENT));
        assert_eq!(its::set(2, &[0; 513], 0), Err(Status::INSUFFICIENT_STORAGE));
        assert_eq!(its::set(2, b"x", 1 << 9), Err(Status::NOT_SUPPORTED));
        its::set(3, b"once", storage_flags::WRITE_ONCE).unwrap();
        assert_eq!(its::set(3, b"twice", 0), Err(Status::NOT_PERMITTED));
        assert_eq!(its::remove(3), Err(Status::NOT_PERMITTED));
    }

    fn its_memory_faults_at_either_alias() {
        // Its Secure alias is refused by the IDAU, and its Non-secure one, which the SAU's window
        // over the expansion SSRAMs includes, by SSRAM2's MPC: the first word and the last.
        let fault = fault_of(|| {
            load(ITS);
        })
        .expect("Non-secure state read ITS");
        assert_eq!(fault.kind, FaultKind::SecureFault);
        assert!(fault.status & sfsr::AUVIOL != 0, "SFSR {:#x}", fault.status);
        for address in [ITS & !SECURE_ALIAS, (ITS & !SECURE_ALIAS) + ITS_SIZE - 4] {
            for write in [false, true] {
                let fault = fault_of(|| {
                    if write {
                        store(address, 0);
                    } else {
                        load(address);
                    }
                })
                .expect("Non-secure state reached ITS at its Non-secure alias");
                assert_eq!(fault.kind, FaultKind::BusFault);
                assert!(fault.status & bfsr::PRECISERR != 0, "BFSR {:#x}", fault.status);
                assert_eq!(fault.address as usize, address);
            }
        }
    }

    fn ps_items_round_trip_and_are_not_in_the_clear() {
        let secret = b"nobody reads this but the Secure image";
        ps::set(10, secret, 0).unwrap();
        let mut out = [0; 64];
        assert_eq!(ps::get(10, 0, &mut out), Ok(secret.len()));
        assert_eq!(&out[..secret.len()], secret);
        assert_eq!(ps::get_info(10).unwrap().size as usize, secret.len());
        let medium: [u8; 2 * SLOT] = core::array::from_fn(medium_byte);
        assert!(!medium.windows(8).any(|w| w == &secret[..8]), "the plaintext is on the medium");
        // A different nonce each time it's written.
        let at = slot_of(10);
        let nonce: [u8; 12] = core::array::from_fn(|i| medium_byte(at + NONCE_AT + i));
        ps::set(10, secret, 0).unwrap();
        assert_ne!(nonce, core::array::from_fn(|i| medium_byte(at + NONCE_AT + i)));
        ps::remove(10).unwrap();
        assert_eq!(ps_reads(10), Err(Status::DOES_NOT_EXIST));
    }

    fn ps_refuses_any_byte_changed() {
        ps::set(11, b"tamper with me", 0).unwrap();
        let at = slot_of(11);
        // Each field of the header, the nonce, the tag, and the data at both ends.
        for offset in [0, 4, UID_AT, 16, 20, NONCE_AT, NONCE_AT + 11, TAG_AT, TAG_AT + 15, DATA_AT, DATA_AT + 13] {
            let before = medium_byte(at + offset);
            set_medium_byte(at + offset, before ^ 0x20);
            let result = ps_reads(11);
            set_medium_byte(at + offset, before);
            assert!(
                matches!(result, Err(Status::INVALID_SIGNATURE | Status::DATA_CORRUPT)),
                "byte {offset} of the slot changed, and the item reads {result:?}"
            );
        }
        // Changing the data, which is what's worth changing, is an authentication failure.
        set_medium_byte(at + DATA_AT, medium_byte(at + DATA_AT) ^ 1);
        assert_eq!(ps_reads(11), Err(Status::INVALID_SIGNATURE));
        set_medium_byte(at + DATA_AT, medium_byte(at + DATA_AT) ^ 1);
        assert_eq!(ps_reads(11), Ok(14));
        ps::remove(11).unwrap();
    }

    fn ps_refuses_an_old_copy_put_back() {
        ps::set(12, b"version one", 0).unwrap();
        let at = slot_of(12);
        let old: [u8; SLOT] = core::array::from_fn(|i| medium_byte(at + i));
        ps::set(12, b"version two", 0).unwrap();
        assert_eq!(slot_of(12), at);
        for (i, byte) in old.iter().enumerate() {
            set_medium_byte(at + i, *byte);
        }
        let mut out = [0; 16];
        assert_eq!(ps::get(12, 0, &mut out), Err(Status::DATA_CORRUPT), "an old copy was believed: {out:?}");
        // Written again, it reads; removed, the old copy is no item at all.
        ps::set(12, b"version three", 0).unwrap();
        assert_eq!(ps::get(12, 0, &mut out), Ok(13));
        ps::remove(12).unwrap();
        for (i, byte) in old.iter().enumerate() {
            set_medium_byte(at + i, *byte);
        }
        assert_eq!(ps::get(12, 0, &mut out), Err(Status::DOES_NOT_EXIST));
    }

    fn ps_written_once_stays() {
        ps::set(13, b"forever", storage_flags::WRITE_ONCE).unwrap();
        assert_eq!(ps::set(13, b"never", 0), Err(Status::NOT_PERMITTED));
        assert_eq!(ps::remove(13), Err(Status::NOT_PERMITTED));
        assert_eq!(ps::get_info(13).unwrap().flags, storage_flags::WRITE_ONCE);
        assert_eq!(ps::set(0, b"x", 0), Err(Status::INVALID_ARGUMENT));
    }
}

hermes::ktest_main!("psa_storage");
