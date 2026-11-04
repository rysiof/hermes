//! ZMS on real flash commands, QEMU's CFI flash, on its `storage` partition: four sectors of 256 KiB.
//! The flash file starts as zeroes, which isn't erased flash, and ZMS has to make something of that.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use hermes::flash_map;
use hermes::zms::Zms;

const SECTOR: usize = 256 * 1024;

fn open() -> Zms<flash_map::Partition<flash_map::FlashDevice>> {
    Zms::new(flash_map::open("storage").unwrap()).unwrap()
}

hermes::ktest! {
    fn flash_of_zeroes_is_mounted_as_empty() {
        let mut store = open();
        store.mount().unwrap();
        assert_eq!(store.sector_size(), SECTOR);
        assert_eq!(store.sector_count(), 4);
        assert_eq!(store.length(1), Err(hermes::zms::ZmsError::NotFound));
    }

    fn big_values_go_round_real_flash_and_what_stays_still_is_kept() {
        let mut store = open();
        store.clear().unwrap();
        store.mount().unwrap();
        store.write(9, b"stays still, and is moved along").unwrap();
        // Big, so as to go round four sectors this big without taking all day.
        let mut changed = vec![0x5a; 60 * 1024];
        for round in 0..24u8 {
            changed[0] = round;
            store.write(u32::from(round % 3), &changed).unwrap();
        }
        let mut store = open();
        store.mount().unwrap();
        let mut back = vec![0; 60 * 1024];
        assert_eq!(store.read(9, &mut back), Ok(31));
        assert_eq!(&back[..31], b"stays still, and is moved along");
        for key in 0..3u8 {
            assert_eq!(store.read(u32::from(key), &mut back), Ok(60 * 1024));
            assert_eq!(back[0], 21 + key);
            assert_eq!(back[1..], changed[1..]);
        }
        for sector in 0..4 {
            assert!(store.sector_cycles(sector).unwrap().unwrap() >= 2, "sector {}", sector);
        }
    }
}

hermes::ktest_main!("pflash_zms");
