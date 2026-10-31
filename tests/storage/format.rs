//! A blank card formatted here, for the host's fsck.fat and mtools to judge.
#![no_std]
#![no_main]

use hermes::fs::{self, FatKind};
use hermes::storage;

hermes::ktest! {
    fn a_blank_card_has_nothing_to_mount() {
        assert!(fs::mount("sd", storage::sd_card().unwrap()).is_err());
    }

    fn formatting_makes_a_good_filesystem() {
        let mut card = storage::sd_card().unwrap();
        assert_eq!(fs::format(&mut card).unwrap(), FatKind::Fat16);
        fs::mount("sd", card).unwrap();
        fs::write("/sd/WRITTEN.TXT", b"written by hermes\n").unwrap();
        fs::create_dir("/sd/DIR").unwrap();
        fs::write("/sd/DIR/ALSO.TXT", b"also").unwrap();
        drop(fs::unmount("sd").unwrap());
    }
}

hermes::ktest_main!("format");
