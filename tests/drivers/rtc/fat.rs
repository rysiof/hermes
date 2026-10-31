//! Files get the real time on a real disk, and the host's tools then read it: see `BUILD.bazel`.
#![no_std]
#![no_main]

use hermes::fs;
use hermes::rtc::{self, DateTime};
use hermes::storage;

const WHEN: DateTime = DateTime::new(2031, 5, 6, 7, 8, 10);

fn mount() {
    fs::mount("sd", storage::sd_card().unwrap()).unwrap();
}

hermes::ktest! {
    fn a_file_has_the_time_it_was_written() {
        mount();
        rtc::get("rtc0").unwrap().set_time(&WHEN).unwrap();
        fs::write("/sd/STAMPED.TXT", b"written\n").unwrap();
        let modified = fs::metadata("/sd/STAMPED.TXT").unwrap().modified.unwrap();
        assert_eq!((modified.year, modified.month, modified.day), (2031, 5, 6));
        let gone = modified.to_unix().unwrap().checked_sub(WHEN.to_unix().unwrap()).unwrap();
        assert!(gone < 60, "{:?}", modified);

        // What the host's tools wrote on it, from the host's real clock, can be read.
        let from_host = fs::metadata("/sd/FROMHOST.TXT").unwrap().modified.unwrap();
        assert!(from_host.year >= 2024, "{:?}", from_host);
        fs::unmount("sd").unwrap();
    }
}

hermes::ktest_main!("rtc_fat");
