//! A partition and NVS by the real flash commands of QEMU's CFI flash, with sectors of 256 KiB.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use hermes::flash_map;
use hermes::nvs::Nvs;
use hermes_kcore::storage::{Flash, StorageError};

const ERASE: usize = 256 * 1024;
const SIZE: usize = 1024 * 1024;

hermes::ktest! {
    fn the_board_says_where_the_partition_is() {
        let info = flash_map::find("storage").unwrap();
        assert_eq!((info.node_label, info.start, info.size), ("storage_partition", 0x100_0000, SIZE));
        let part = flash_map::open("storage_partition").unwrap();
        assert_eq!(part.geometry().erase_size, ERASE);
        assert_eq!(part.geometry().size, SIZE);
    }

    fn it_goes_to_the_right_place_on_the_chip() {
        let mut part = flash_map::open("storage").unwrap();
        part.erase(0, ERASE).unwrap();
        part.write(0, &[0x12, 0x34, 0x56, 0x78]).unwrap();
        let mut chip = hermes::storage::cfi_flash().unwrap();
        let mut back = [0; 4];
        chip.read(0x100_0000, &mut back).unwrap();
        assert_eq!(back, [0x12, 0x34, 0x56, 0x78]);
        assert_eq!(part.write(SIZE, &[0; 4]), Err(StorageError::OutOfRange));
        assert_eq!(part.erase(SIZE, ERASE), Err(StorageError::OutOfRange));
    }

    fn nvs_goes_round_real_flash_and_keeps_what_stays_still() {
        let mut store = Nvs::new(flash_map::open("storage").unwrap(), [0; 2]).unwrap();
        store.format().unwrap();
        store.write(9, b"stays still").unwrap();
        // Big, so as to get round four sectors this big without taking all day.
        let value = vec![0x5a; 60 * 1024];
        let mut changed = value.clone();
        for round in 0..24u8 {
            changed[0] = round;
            store.write(u16::from(round % 3), &changed).unwrap();
        }
        let (flash, memory) = store.release();
        let mut store = Nvs::new(flash, memory).unwrap();
        store.mount().unwrap();
        let mut back = vec![0; 60 * 1024];
        assert_eq!(store.read(9, &mut back), Ok(11));
        assert_eq!(&back[..11], b"stays still");
        for key in 0..3u8 {
            assert_eq!(store.read(u16::from(key), &mut back), Ok(60 * 1024));
            assert_eq!(back[0], 21 + key);
            assert_eq!(back[1..], value[1..]);
        }
        assert!(!store.damaged().unwrap());
    }
}

hermes::ktest_main!("pflash_nvs");
