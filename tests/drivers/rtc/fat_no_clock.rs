//! A file on a real disk from a build with no clock, for the host's tools to read: see `BUILD.bazel`.
#![no_std]
#![no_main]

use hermes::fs;
use hermes::storage;

hermes::ktest! {
    fn a_file_says_1980_to_anyone_who_reads_it() {
        fs::mount("sd", storage::sd_card().unwrap()).unwrap();
        fs::write("/sd/PLAIN.TXT", b"x").unwrap();
        fs::unmount("sd").unwrap();
    }
}

hermes::ktest_main!("rtc_fat_no_clock");
