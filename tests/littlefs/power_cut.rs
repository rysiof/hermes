//! littlefs on QEMU's CFI flash, with QEMU killed in the middle of writing, again and again, on the
//! same flash: see `tools/qemu_runner/power_cut.py`. Each boot checks that every file is whole, as one
//! generation or the next, and that a log appended to holds only whole records, then writes several
//! generations more. After the last boot, littlefs's C library checks the same of the flash.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;
use hermes::littlefs::{self, Error, OpenFlags};
use hermes::{println, test};

include!("common.rs");

const PARTITION: &str = "lfs_partition";
const FILES: u32 = 3;
const ROUNDS: u32 = 60;
const CASES: usize = 4;

/// How long file `k` is at generation `generation`: one small enough to be inline, one of a few
/// kilobytes, and one of tens of kilobytes, which only changes every third generation. Skip lists of
/// more than one of these 256 KiB blocks are `pflash.rs`'s, as each takes seconds to write here.
fn length(k: u32, generation: u32) -> usize {
    match k {
        0 => 20 + (generation as usize * 13) % 300,
        1 => 1000 + (generation as usize * 977) % 8000,
        _ => 30_000 + (generation as usize * 4099) % 10_000,
    }
}

fn contents(k: u32, generation: u32) -> Vec<u8> {
    let mut data = Vec::from(generation.to_le_bytes());
    data.extend(pattern(generation * FILES + k, length(k, generation)));
    data
}

fn record(generation: u32) -> [u8; 8] {
    let mut out = [0; 8];
    out[..4].copy_from_slice(&generation.to_le_bytes());
    out[4..].copy_from_slice(&hermes_kcore::crc::crc32_ieee(&generation.to_le_bytes()).to_le_bytes());
    out
}

fn read_or_none(path: &str) -> Option<Vec<u8>> {
    match littlefs::read(path) {
        Ok(data) => Some(data),
        Err(Error::NoEntry) => None,
        Err(error) => panic!("reading {path}: {error:?}"),
    }
}

/// Checks everything, and returns the generation the last boot got to.
fn check() -> u32 {
    let generation = read_or_none("/lfs/gen").map_or(0, |data| u32::from_le_bytes(data[..4].try_into().unwrap()));
    for k in 0..FILES {
        // The big one is only written every third generation.
        let every = if k == 2 { 3 } else { 1 };
        let Some(data) = read_or_none(&format!("/lfs/d/f{k}")) else {
            assert!(generation < every, "f{k} is missing at generation {generation}");
            continue;
        };
        let theirs = u32::from_le_bytes(data[..4].try_into().unwrap());
        assert!(
            theirs <= generation + 1 && theirs + every > generation,
            "f{k} is at generation {theirs}, with the rest at {generation}"
        );
        assert!(data == contents(k, theirs), "f{k} isn't whole: {} bytes", data.len());
    }
    let log = read_or_none("/lfs/log").unwrap_or_default();
    assert!(
        log.len().is_multiple_of(8),
        "the log has a torn record: {} bytes",
        log.len()
    );
    for (index, chunk) in log.chunks(8).enumerate() {
        assert_eq!(chunk, record(index as u32 + 1), "log record {index}");
    }
    let last = (log.len() / 8) as u32;
    assert!(
        last == generation || last == generation + 1,
        "the log is at {last}, the rest at {generation}"
    );
    generation
}

fn write_generation(generation: u32) {
    for k in 0..FILES {
        if k == 2 && !generation.is_multiple_of(3) {
            continue;
        }
        // Written aside, then renamed over the old one, which is atomic as one commit.
        littlefs::write("/lfs/d/tmp", &contents(k, generation)).unwrap();
        littlefs::rename("/lfs/d/tmp", &format!("/lfs/d/f{k}")).unwrap();
    }
    let mut log = littlefs::File::open("/lfs/log", OpenFlags::APPEND).unwrap();
    // The last boot may have got as far as this generation's record before the power went, but not
    // to saying it had: that record goes, to be written again.
    log.truncate((generation - 1) * 8).unwrap();
    log.write(&record(generation)).unwrap();
    log.close().unwrap();
    littlefs::write("/lfs/gen", &generation.to_le_bytes()).unwrap();
}

fn entry() {
    test::begin("littlefs_power_cut", CASES);
    test::case("mounts_whatever_the_last_boot_left", || {
        littlefs::mount_or_format("lfs", PARTITION).unwrap();
        match littlefs::mkdir("/lfs/d") {
            Ok(()) | Err(Error::Exists) => {}
            Err(error) => panic!("{error:?}"),
        }
    });
    let mut generation = 0;
    test::case("every_file_is_whole", || generation = check());
    println!("generation {generation}");
    println!("HERMES-POWER-CUT-WINDOW");
    test::case("writes_more_generations", || {
        for _ in 0..ROUNDS {
            generation += 1;
            write_generation(generation);
            println!("wrote generation {generation}");
        }
    });
    println!("HERMES-POWER-CUT-DONE");
    test::case("and_reads_them_back_whole", || assert_eq!(check(), generation));
    littlefs::unmount("lfs").unwrap();
    test::finish(CASES);
    hermes::exit(hermes::ExitCode::Success)
}

hermes::main!(entry);
