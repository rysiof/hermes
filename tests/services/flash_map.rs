//! Partitions from the devicetree, and NVS on them, on flash in RAM on every board.
#![no_std]
#![no_main]

use hermes::flash_map;
use hermes::nvs::{Nvs, NvsError};
use hermes_kcore::storage::Flash;
use hermes_kcore::storage::StorageError;

const ERASE: usize = 0x1000;

/// Ready for a test, whatever the one before it left.
fn wiped(name: &str) -> flash_map::Partition<flash_map::FlashDevice> {
    let mut part = flash_map::open(name).unwrap();
    let size = part.geometry().size;
    part.erase(0, size).unwrap();
    part
}

hermes::ktest! {
    fn the_devicetree_decides_what_there_is() {
        let info = flash_map::find("first_partition").unwrap();
        assert_eq!((info.name, info.start, info.size, info.read_only), ("first", 0, 0x4000, false));
        assert_eq!(flash_map::find("first"), Some(info), "by its label too");
        let second = flash_map::find("second_partition").unwrap();
        assert_eq!((second.name, second.start, second.size), ("second_partition", 0x4000, 0x8000));
        assert!(flash_map::find("locked").unwrap().read_only);
        assert_eq!(flash_map::find("nothing"), None);
        // Besides these, some boards have flash of their own, with a partition of its own.
        assert!(flash_map::all().count() >= 4);
        assert!(matches!(flash_map::open("nothing"), Err(StorageError::NoDevice)));
    }

    fn a_partition_has_its_own_geometry() {
        let part = flash_map::open("second").or_else(|_| flash_map::open("second_partition")).unwrap();
        let geometry = part.geometry();
        assert_eq!(geometry.size, 0x8000);
        assert_eq!(geometry.erase_size, ERASE);
        assert_eq!(geometry.write_size, 4);
    }

    fn the_simulated_flash_keeps_the_rules() {
        let mut part = wiped("first");
        let mut back = [0; 8];
        part.read(0, &mut back).unwrap();
        assert_eq!(back, [0xff; 8], "erased means all ones");
        part.write(0, &[0xf0; 4]).unwrap();
        assert_eq!(part.write(1, &[0; 4]), Err(StorageError::Misaligned));
        assert_eq!(part.write(0, &[0; 3]), Err(StorageError::Misaligned));
        assert_eq!(part.write(0, &[0xf1; 4]), Err(StorageError::NotErased));
        part.write(0, &[0x70; 4]).unwrap();
        part.read(0, &mut back[..4]).unwrap();
        assert_eq!(back[..4], [0x70; 4]);
        assert_eq!(part.erase(1, ERASE), Err(StorageError::Misaligned));
        part.erase(0, ERASE).unwrap();
        part.read(0, &mut back[..4]).unwrap();
        assert_eq!(back[..4], [0xff; 4]);
    }

    fn a_partition_cant_reach_the_next() {
        let mut first = wiped("first");
        let mut second = wiped("second_partition");
        second.write(0, &[1, 2, 3, 4]).unwrap();
        let size = first.geometry().size;
        assert_eq!(first.write(size, &[0; 4]), Err(StorageError::OutOfRange));
        assert_eq!(first.erase(size, ERASE), Err(StorageError::OutOfRange));
        assert_eq!(first.erase(0, size + ERASE), Err(StorageError::OutOfRange));
        first.erase(0, size).unwrap();
        let mut back = [0; 4];
        second.read(0, &mut back).unwrap();
        assert_eq!(back, [1, 2, 3, 4]);
        // And each is where the devicetree says on the flash they share.
        first.write(size - 4, &[9; 4]).unwrap();
        second.read(0, &mut back).unwrap();
        assert_eq!(back, [1, 2, 3, 4]);
    }

    fn read_only_means_it() {
        let mut part = flash_map::open("locked").unwrap();
        assert_eq!(part.write(0, &[0; 4]), Err(StorageError::ReadOnly));
        assert_eq!(part.erase(0, ERASE), Err(StorageError::ReadOnly));
        part.read(0, &mut [0; 4]).unwrap();
    }

    fn nvs_goes_on_a_partition_and_stays_in_it() {
        let mut other = wiped("second_partition");
        other.write(0, &[5; 4]).unwrap();
        let mut store = Nvs::new(wiped("first"), [0; 2]).unwrap();
        assert_eq!(store.mount(), Err(NvsError::NotFormatted));
        store.format().unwrap();
        store.write(1, b"hello").unwrap();
        store.write(2, b"world").unwrap();
        store.write(1, b"again").unwrap();
        store.delete(2).unwrap();
        let (flash, memory) = store.release();
        let mut store = Nvs::new(flash, memory).unwrap();
        store.mount().unwrap();
        let mut back = [0; 8];
        assert_eq!(store.read(1, &mut back), Ok(5));
        assert_eq!(&back[..5], b"again");
        assert_eq!(store.read(2, &mut back), Err(NvsError::NotFound));
        other.read(0, &mut back[..4]).unwrap();
        assert_eq!(back[..4], [5; 4]);
    }

    fn nvs_goes_round_the_sectors_many_times_and_keeps_what_stays_still() {
        let mut store = Nvs::new(wiped("first"), [0; 2]).unwrap();
        store.format().unwrap();
        store.write(9, b"stays still").unwrap();
        let mut value = [0; 256];
        // Four sectors of 4 KiB, a few times over.
        for round in 0..300u32 {
            value.fill(round as u8);
            store.write((round % 4) as u16, &value).unwrap();
        }
        let mut back = [0; 256];
        assert_eq!(store.read(9, &mut back), Ok(11));
        assert_eq!(&back[..11], b"stays still");
        for key in 0..4u32 {
            assert_eq!(store.read(key as u16, &mut back), Ok(256));
            assert_eq!(back[0], (296 + key) as u8);
        }
        assert!(!store.damaged().unwrap());
    }
}

hermes::ktest_main!("flash_map");
