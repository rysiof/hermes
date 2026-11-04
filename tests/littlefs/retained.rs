//! littlefs on flash simulated in retained RAM, so on every board, across real warm resets, with
//! QEMU's own log as the witness that they happened. A cold reset loses it all, as power would.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::boot::{self, BootReason};
use hermes::littlefs::{self, Error, OpenFlags};
use hermes::{ResetKind, test};

include!("common.rs");

const PARTITION: &str = "lfs_partition";
const CASES: usize = 5;

fn first_boot() {
    test::begin("littlefs_retained", CASES);
    test::case("formats_and_writes", || {
        assert_eq!(littlefs::mount("lfs", PARTITION).err(), Some(Error::Corrupt));
        littlefs::mount_or_format("lfs", PARTITION).unwrap();
        littlefs::mkdir("/lfs/dir").unwrap();
        littlefs::write("/lfs/dir/small", b"kept across a reset").unwrap();
        // Bigger than a 4 KiB block, so a skip list.
        littlefs::write("/lfs/big", &pattern(5, 9000)).unwrap();
        littlefs::write("/lfs/gone", b"removed next time").unwrap();
    });
    test::case("an_unsynced_write_isnt_there_yet", || {
        let mut file = littlefs::File::open("/lfs/big", OpenFlags::APPEND).unwrap();
        file.write(b"not synced").unwrap();
        // Dropped by the reset rather than closed: littlefs only ever has what was synced.
        core::mem::forget(file);
    });
    boot::sys_reboot(ResetKind::Warm);
}

fn second_boot() {
    test::resume();
    test::case("what_was_synced_survived_a_warm_reset", || {
        littlefs::mount("lfs", PARTITION).unwrap();
        assert_eq!(littlefs::read("/lfs/dir/small").unwrap(), b"kept across a reset");
        assert_eq!(littlefs::read("/lfs/big").unwrap(), pattern(5, 9000));
        littlefs::rename("/lfs/dir/small", "/lfs/moved").unwrap();
        littlefs::remove("/lfs/gone").unwrap();
        let mut file = littlefs::File::open("/lfs/big", OpenFlags::APPEND).unwrap();
        file.write(b"synced").unwrap();
        file.close().unwrap();
    });
    boot::sys_reboot(ResetKind::Warm);
}

fn third_boot() {
    test::resume();
    test::case("and_so_did_the_changes", || {
        littlefs::mount("lfs", PARTITION).unwrap();
        assert_eq!(littlefs::read("/lfs/moved").unwrap(), b"kept across a reset");
        assert_eq!(littlefs::stat("/lfs/gone").err(), Some(Error::NoEntry));
        assert_eq!(littlefs::stat("/lfs/dir/small").err(), Some(Error::NoEntry));
        let mut expected = pattern(5, 9000);
        expected.extend_from_slice(b"synced");
        assert_eq!(littlefs::read("/lfs/big").unwrap(), expected);
    });
    test::case("the_directory_can_go_now_its_empty", || {
        littlefs::remove("/lfs/dir").unwrap();
        assert_eq!(littlefs::read_dir("/lfs/").unwrap().len(), 2);
        littlefs::unmount("lfs").unwrap();
    });
    test::finish(CASES);
    hermes::exit(hermes::ExitCode::Success)
}

fn entry() {
    match (boot::reason(), boot::warm_boots()) {
        (BootReason::PowerOn, _) => first_boot(),
        (BootReason::SoftwareWarm, 1) => second_boot(),
        (BootReason::SoftwareWarm, 2) => third_boot(),
        (reason, boots) => panic!("unexpected boot: {reason:?} after {boots} warm ones"),
    }
}

hermes::main!(entry);
