//! Parallel NOR flash, by its real command set.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use hermes::fs;
use hermes::storage::{self, Flash, StorageError};

const ERASE: usize = 256 * 1024;

hermes::ktest! {
    fn the_chip_answers_a_cfi_query() {
        let flash = storage::cfi_flash().unwrap();
        assert_eq!(flash.geometry().erase_size, ERASE);
        assert!(flash.geometry().size >= 32 * 1024 * 1024);
    }

    fn erase_program_and_read_work_as_flash_does() {
        let mut flash = storage::cfi_flash().unwrap();
        flash.erase(0, ERASE).unwrap();
        let mut back = [0; 16];
        flash.read(0, &mut back).unwrap();
        assert_eq!(back, [0xff; 16], "erased means all ones");
        flash.write(0, &[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0]).unwrap();
        flash.read(0, &mut back[..8]).unwrap();
        assert_eq!(back[..8], [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0]);
        // Reading resumes after each command, including at an odd address.
        flash.read(3, &mut back[..2]).unwrap();
        assert_eq!(back[..2], [0x78, 0x9a]);
        // Bits can only be cleared without an erase.
        flash.write(0, &[0x02, 0x04, 0x06, 0x08]).unwrap();
        flash.read(0, &mut back[..4]).unwrap();
        assert_eq!(back[..4], [0x02, 0x04, 0x06, 0x08]);
        flash.erase(0, ERASE).unwrap();
        flash.read(0, &mut back[..4]).unwrap();
        assert_eq!(back[..4], [0xff; 4]);
    }

    fn other_blocks_are_left_alone() {
        let mut flash = storage::cfi_flash().unwrap();
        flash.erase(0, 2 * ERASE).unwrap();
        flash.write(ERASE, &[0x55; 4]).unwrap();
        flash.erase(0, ERASE).unwrap();
        let mut back = [0; 4];
        flash.read(ERASE, &mut back).unwrap();
        assert_eq!(back, [0x55; 4]);
    }

    fn bad_requests_never_reach_the_chip() {
        let mut flash = storage::cfi_flash().unwrap();
        assert_eq!(flash.write(1, &[0; 4]), Err(StorageError::Misaligned));
        assert_eq!(flash.write(0, &[0; 3]), Err(StorageError::Misaligned));
        assert_eq!(flash.erase(1, ERASE), Err(StorageError::Misaligned));
        let size = flash.geometry().size;
        assert_eq!(flash.write(size, &[0; 4]), Err(StorageError::OutOfRange));
        assert_eq!(flash.erase(size, ERASE), Err(StorageError::OutOfRange));
    }

    fn a_filesystem_goes_on_flash_and_survives_a_fresh_look() {
        let mut disk = storage::flash_as_disk(storage::cfi_flash().unwrap()).unwrap();
        fs::format(&mut disk).unwrap();
        fs::mount("flash", disk).unwrap();
        fs::write("/flash/A.BIN", &vec![1; 100_000]).unwrap();
        fs::write("/flash/B.BIN", &vec![2; 1000]).unwrap();
        drop(fs::unmount("flash").unwrap());
        let disk = storage::flash_as_disk(storage::cfi_flash().unwrap()).unwrap();
        fs::mount("flash", disk).unwrap();
        assert_eq!(fs::read("/flash/A.BIN").unwrap(), vec![1; 100_000]);
        assert_eq!(fs::read("/flash/B.BIN").unwrap(), vec![2; 1000]);
        drop(fs::unmount("flash").unwrap());
    }
}

hermes::ktest_main!("pflash");
