//! littlefs on QEMU's CFI flash, with littlefs's own C library on the other side: it made the files
//! this reads, before the run, and checks the ones this writes, after. See `disk_peer.py`.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use hermes::littlefs::{self, Error, OpenFlags};
use hermes::test;

include!("common.rs");

const PARTITION: &str = "lfs_partition";
const CASES: usize = 3;

fn reads_what_littlefs_c_wrote() {
    littlefs::mount("lfs", PARTITION).unwrap();
    assert_eq!(littlefs::read("/lfs/hello.txt").unwrap(), b"from littlefs C\n");
    assert_eq!(littlefs::read("/lfs/dir/big.bin").unwrap(), pattern(1, 300_000));
    let mut names: Vec<String> = littlefs::read_dir("/lfs/dir")
        .unwrap()
        .iter()
        .map(|info| String::from(info.name()))
        .collect();
    names.sort();
    assert_eq!(names, ["big.bin", "log", "remove_me", "sub"]);
    assert!(littlefs::stat("/lfs/dir/sub").unwrap().is_dir);
    assert_eq!(littlefs::stat("/lfs/dir/log").unwrap().size, 10);
}

fn writes_for_littlefs_c_to_read() {
    littlefs::write("/lfs/from_hermes.txt", b"written by hermes\n").unwrap();
    littlefs::mkdir("/lfs/out").unwrap();
    // More than one 256 KiB block, so a skip list with a pointer in it.
    littlefs::write("/lfs/out/big.bin", &pattern(2, 600_000)).unwrap();
    littlefs::rename("/lfs/hello.txt", "/lfs/out/hello.txt").unwrap();
    littlefs::remove("/lfs/dir/remove_me").unwrap();
    let mut log = littlefs::File::open("/lfs/dir/log", OpenFlags::APPEND).unwrap();
    log.write(b"+hermes").unwrap();
    log.close().unwrap();
    assert_eq!(littlefs::remove("/lfs/dir"), Err(Error::NotEmpty));
}

fn it_all_reads_back_after_mounting_again() {
    littlefs::unmount("lfs").unwrap();
    littlefs::mount("lfs", PARTITION).unwrap();
    assert_eq!(littlefs::read("/lfs/out/hello.txt").unwrap(), b"from littlefs C\n");
    assert_eq!(littlefs::read("/lfs/out/big.bin").unwrap(), pattern(2, 600_000));
    assert_eq!(littlefs::read("/lfs/dir/log").unwrap(), b"0123456789+hermes");
    assert_eq!(littlefs::stat("/lfs/hello.txt").err(), Some(Error::NoEntry));
    assert_eq!(littlefs::stat("/lfs/dir/remove_me").err(), Some(Error::NoEntry));
    let (used, blocks) = littlefs::usage("lfs").unwrap();
    assert_eq!(blocks, 16);
    assert!((6..blocks).contains(&used), "{used} of {blocks} blocks in use");
    littlefs::unmount("lfs").unwrap();
}

// In this order, which `ktest!` doesn't promise.
fn entry() {
    test::begin("littlefs_pflash", CASES);
    test::case("reads_what_littlefs_c_wrote", reads_what_littlefs_c_wrote);
    test::case("writes_for_littlefs_c_to_read", writes_for_littlefs_c_to_read);
    test::case(
        "it_all_reads_back_after_mounting_again",
        it_all_reads_back_after_mounting_again,
    );
    test::finish(CASES);
    hermes::exit(hermes::ExitCode::Success)
}

hermes::main!(entry);
