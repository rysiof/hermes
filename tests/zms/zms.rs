//! ZMS on a partition of flash in RAM, on every board: four sectors of 4 KiB, written by words.
#![no_std]
#![no_main]

use hermes::flash_map;
use hermes::zms::{Zms, ZmsError};

type Store = Zms<flash_map::Partition<flash_map::FlashDevice>>;

/// A store with nothing in it, whatever the test before left.
fn fresh() -> Store {
    let mut store = Zms::new(flash_map::open("zms").unwrap()).unwrap();
    store.clear().unwrap();
    store.mount().unwrap();
    store
}

/// The same flash, looked at again from nothing.
fn reopened(store: Store) -> Store {
    store.release();
    let mut store = Zms::new(flash_map::open("zms").unwrap()).unwrap();
    store.mount().unwrap();
    store
}

fn value(round: u32, id: u32, length: usize) -> [u8; 200] {
    let mut bytes = [0; 200];
    for (index, byte) in bytes[..length].iter_mut().enumerate() {
        *byte = (round as usize * 7 + id as usize * 13 + index) as u8;
    }
    bytes
}

hermes::ktest! {
    fn the_partition_is_four_sectors() {
        let store = fresh();
        assert_eq!(store.sector_count(), 4);
        assert_eq!(store.sector_size(), 4096);
    }

    fn values_small_and_big_come_back_after_a_fresh_look() {
        let mut store = fresh();
        store.write(1, b"in ATE").unwrap();
        store.write(0xdead_beef, &value(0, 2, 150)[..150]).unwrap();
        store.write(3, b"deleted").unwrap();
        store.delete(3).unwrap();
        let mut store = reopened(store);
        let mut buffer = [0; 200];
        assert_eq!(store.read(1, &mut buffer), Ok(6));
        assert_eq!(&buffer[..6], b"in ATE");
        assert_eq!(store.read(0xdead_beef, &mut buffer), Ok(150));
        assert_eq!(buffer[..150], value(0, 2, 150)[..150]);
        assert_eq!(store.read(3, &mut buffer), Err(ZmsError::NotFound));
        assert_eq!(store.length(0xdead_beef), Ok(150));
    }

    fn going_round_the_ring_keeps_everything_live() {
        let mut store = fresh();
        // Never changes, but moves along with every lap.
        store.write(1000, &value(9, 9, 40)[..40]).unwrap();
        for round in 0..200 {
            for id in 0..4 {
                let length = 9 + (round as usize + id as usize) % 120;
                store.write(id, &value(round, id, length)[..length]).unwrap();
            }
        }
        let mut store = reopened(store);
        let mut buffer = [0; 200];
        for id in 0..4 {
            let length = 9 + (199 + id as usize) % 120;
            assert_eq!(store.read(id, &mut buffer), Ok(length), "{}", id);
            assert_eq!(buffer[..length], value(199, id, length)[..length]);
        }
        assert_eq!(store.read(1000, &mut buffer), Ok(40));
        assert_eq!(buffer[..40], value(9, 9, 40)[..40]);
        // Every sector has been round many times, and evenly.
        let cycles: [u32; 4] = core::array::from_fn(|sector| store.sector_cycles(sector).unwrap().unwrap());
        let (least, most) = (cycles.iter().min().unwrap(), cycles.iter().max().unwrap());
        assert!(*least >= 4, "{:?}", cycles);
        assert!(most - least <= 1, "{:?}", cycles);
    }

    fn history_and_a_walk_of_whats_live() {
        let mut store = fresh();
        for round in 0..3u8 {
            store.write(7, &[round; 20]).unwrap();
        }
        store.write(8, b"x").unwrap();
        store.write(9, b"y").unwrap();
        store.delete(9).unwrap();
        let mut buffer = [0; 20];
        assert_eq!(store.read_hist(7, Some(&mut buffer), 2), Ok(20));
        assert_eq!(buffer, [0; 20]);
        assert_eq!(store.read_hist(7, Some(&mut buffer), 3), Err(ZmsError::NotFound));
        let mut cursor = store.live().unwrap();
        let mut seen = [0u32; 4];
        let mut count = 0;
        while let Some((id, _)) = store.next_live(&mut cursor).unwrap() {
            seen[count] = id;
            count += 1;
        }
        seen[..count].sort();
        assert_eq!(&seen[..count], &[7, 8]);
        let free = store.calc_free_space().unwrap();
        assert!(free > 2 * 4096 && free < 3 * 4096, "{}", free);
    }

    fn a_full_store_says_so_and_a_deletion_still_fits() {
        let mut store = fresh();
        let mut id = 0;
        let error = loop {
            match store.write(id, &[id as u8; 1000]) {
                Ok(_) => id += 1,
                Err(error) => break error,
            }
        };
        assert_eq!(error, ZmsError::NoSpace);
        assert!(id >= 8, "{}", id);
        store.delete(0).unwrap();
        store.write(id, &[1; 1000]).unwrap();
    }
}

hermes::ktest_main!("zms");
