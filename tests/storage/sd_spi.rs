//! An SD card in SPI mode, QEMU's `sd-card-spi` behind `ssi-sd` on `sifive_u`'s QSPI2, through SiFive's SPI
//! controller, holding a filesystem the host's tools made and check after.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use hermes::fs;
use hermes::storage::{self, BlockDevice, CardKind, SECTOR_SIZE, StorageError};

fn mount() {
    fs::mount("sd", storage::spi_sd_card().unwrap()).unwrap();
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
        let card = storage::spi_sd_card().unwrap();
        let sectors = card.sector_count();
        // The test's own disk is 64 MiB, which is a standard capacity card, or 4 GiB, which is a high one.
        match card.kind() {
            CardKind::SdStandard => assert_eq!(sectors, 64 * 2048),
            CardKind::SdHigh => assert_eq!(sectors, 4096 * 2048),
            CardKind::Mmc => panic!("an SD card, in SPI mode"),
        }
    }

    fn every_block_read_comes_with_its_crc_right() {
        let mut card = storage::spi_sd_card().unwrap();
        let mut buffer = vec![0; 64 * SECTOR_SIZE];
        card.read(0, &mut buffer).unwrap();
        // QEMU sends a real CRC16 with each block, which has to have matched first time.
        assert_eq!(card.retries(), 0);
        // The boot sector's signature, which mkfs.fat wrote.
        assert_eq!(buffer[510..512], [0x55, 0xaa]);
    }

    fn sectors_can_be_read_and_written_directly() {
        let mut card = storage::spi_sd_card().unwrap();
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
        assert_eq!(card.read(last, &mut back[..100]), Err(StorageError::Misaligned));
    }

    fn a_file_from_the_host_can_be_read() {
        mount();
        assert_eq!(fs::read("/sd/FROMHOST.TXT").unwrap(), b"from the host\n");
        drop(fs::unmount("sd").unwrap());
    }

    fn files_written_here_hold_up_for_the_host_to_check() {
        mount();
        fs::write("/sd/WRITTEN.TXT", b"written by hermes over spi\n").unwrap();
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
        // Bigger than a cluster on either, and than the cache.
        let big = pattern(5, 40_000);
        fs::write("/sd/BIG.BIN", &big).unwrap();
        assert_eq!(fs::read("/sd/BIG.BIN").unwrap(), big);
        drop(fs::unmount("sd").unwrap());
    }

    fn it_all_comes_back_after_a_fresh_look_at_the_card() {
        mount();
        assert_eq!(fs::read("/sd/WRITTEN.TXT").unwrap(), b"written by hermes over spi\n");
        assert_eq!(fs::read_dir("/sd/DIR").unwrap().len(), 6);
        drop(fs::unmount("sd").unwrap());
    }
}

hermes::ktest_main!("sd_spi");
