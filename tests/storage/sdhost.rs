//! The Raspberry Pi 4's SD card on the BCM2835 SDHost, QEMU's `bcm2835-sdhost` on `raspi4b` with the card
//! moved to it from the SDHCI by GPIO's function select, holding a filesystem the host's tools made and check
//! after.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use hermes::fs;
use hermes::storage::{self, BlockDevice, CardKind, SECTOR_SIZE, StorageError};

fn mount() {
    fs::mount("sd", storage::sdhost_card().unwrap()).unwrap();
}

/// Bytes that are different for each seed: the seed goes in before the multiplication, as added after it
/// only the lowest byte would change, and it's the highest that's taken.
fn pattern(seed: u32, bytes: usize) -> Vec<u8> {
    (0..bytes as u32)
        .map(|i| {
            (i ^ seed.wrapping_mul(0x9e37_79b9))
                .wrapping_mul(2_654_435_761)
                .to_le_bytes()[3]
        })
        .collect()
}

hermes::ktest! {
    fn the_card_answers_with_its_real_size_and_kind() {
        let card = storage::sdhost_card().unwrap();
        match card.kind() {
            CardKind::SdStandard => assert_eq!(card.sector_count(), 64 * 2048),
            CardKind::SdHigh => assert_eq!(card.sector_count(), 4096 * 2048),
            CardKind::Mmc => panic!("an SD card"),
        }
    }

    fn sectors_can_be_read_and_written_directly() {
        let mut card = storage::sdhost_card().unwrap();
        let last = card.sector_count() - 1;
        let mut original = vec![0; 3 * SECTOR_SIZE];
        card.read(last - 2, &mut original).unwrap();
        let data = pattern(1, 3 * SECTOR_SIZE);
        card.write(last - 2, &data).unwrap();
        let mut back = vec![0; 3 * SECTOR_SIZE];
        card.read(last - 2, &mut back).unwrap();
        assert_eq!(back, data);
        card.write(last - 2, &original).unwrap();
        assert_eq!(card.read(last + 1, &mut back[..SECTOR_SIZE]), Err(StorageError::OutOfRange));
    }

    fn a_file_from_the_host_can_be_read() {
        mount();
        assert_eq!(fs::read("/sd/FROMHOST.TXT").unwrap(), b"from the host\n");
        drop(fs::unmount("sd").unwrap());
    }

    fn files_written_here_hold_up_for_the_host_to_check() {
        mount();
        fs::write("/sd/WRITTEN.TXT", b"written by hermes on the sdhost\n").unwrap();
        fs::create_dir("/sd/DIR").unwrap();
        for index in 0..12 {
            fs::write(&format!("/sd/DIR/F{index}.BIN"), &vec![index as u8; 1000 + index * 300]).unwrap();
        }
        for index in (0..12).step_by(2) {
            fs::remove_file(&format!("/sd/DIR/F{index}.BIN")).unwrap();
        }
        for index in (1..12).step_by(2) {
            assert_eq!(fs::read(&format!("/sd/DIR/F{index}.BIN")).unwrap(), vec![index as u8; 1000 + index * 300]);
        }
        let big = pattern(5, 40_000);
        fs::write("/sd/BIG.BIN", &big).unwrap();
        assert_eq!(fs::read("/sd/BIG.BIN").unwrap(), big);
        drop(fs::unmount("sd").unwrap());
    }

    fn it_all_comes_back_after_a_fresh_look_at_the_card() {
        mount();
        assert_eq!(fs::read("/sd/WRITTEN.TXT").unwrap(), b"written by hermes on the sdhost\n");
        assert_eq!(fs::read_dir("/sd/DIR").unwrap().len(), 6);
        drop(fs::unmount("sd").unwrap());
    }
}

hermes::ktest_main!("sdhost");
