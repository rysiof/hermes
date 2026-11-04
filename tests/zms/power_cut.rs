//! ZMS losing power for real: the runner kills QEMU while this writes to its CFI flash, whose file
//! outlives it, and boots it again on the same file. Every boot checks that what the one before left
//! is whole, then writes generation after generation of values, then checks them.
//!
//! Before the window for a cut opens, the sector being written is filled nearly to its end, so that
//! the window has a sector closed and the next collected in it, which is what can go most wrong.
//!
//! A generation writes every key with values derived from the generation and the key, of lengths that
//! change, then writes the generation's number. So after any cut, each key holds the stored generation
//! or the next, and all of its bytes are what that generation would have made.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use hermes::flash_map;
use hermes::zms::{Zms, ZmsError};
use hermes::{println, test};

const KEYS: u32 = 12;
const GENERATION: u32 = 0x100;
const BOOTS: u32 = 0x101;
const ROUNDS: u32 = 300;
const FILL: u32 = 0x102;
/// What a generation takes, at most, with its ATEs.
const GENERATION_ROOM: usize = KEYS as usize * (1564 + 16) + 32;
const CASES: usize = 2;

type Store = Zms<flash_map::Partition<flash_map::FlashDevice>>;

fn expected(generation: u32, key: u32) -> Vec<u8> {
    let length = 64 + ((generation * 31 + key * 17) % 1500) as usize;
    let mut bytes: Vec<u8> = (0..length)
        .map(|index| (generation as usize * 3 + key as usize * 11 + index * 7) as u8)
        .collect();
    bytes[..4].copy_from_slice(&generation.to_le_bytes());
    bytes
}

fn read_u32(store: &mut Store, id: u32) -> u32 {
    let mut bytes = [0; 4];
    match store.read(id, &mut bytes) {
        Ok(4) => u32::from_le_bytes(bytes),
        Err(ZmsError::NotFound) => 0,
        other => panic!("key {:#x}: {:?}", id, other),
    }
}

/// Every key holds a whole value, of the stored generation or the one after it. Returns the stored one.
fn check(store: &mut Store) -> u32 {
    let generation = read_u32(store, GENERATION);
    let mut buffer = vec![0; 2048];
    for key in 0..KEYS {
        let length = match store.read(key, &mut buffer) {
            Ok(length) => length,
            Err(ZmsError::NotFound) if generation == 0 => continue,
            Err(error) => panic!("key {} at generation {}: {:?}", key, generation, error),
        };
        let held = u32::from_le_bytes(buffer[..4].try_into().unwrap());
        assert!(
            held == generation || held == generation + 1,
            "key {} holds generation {}, with {} stored",
            key,
            held,
            generation
        );
        assert_eq!(&buffer[..length], &expected(held, key)[..], "key {}", key);
    }
    generation
}

fn entry() {
    let mut store: Store = Zms::new(flash_map::open("storage").unwrap()).unwrap();
    store.mount_force().unwrap();
    test::begin("zms_power_cut", CASES);
    let mut generation = 0;
    test::case("what_the_last_boot_left_is_whole", || {
        generation = check(&mut store);
    });
    let boots = read_u32(&mut store, BOOTS) + 1;
    store.write(BOOTS, &boots.to_le_bytes()).unwrap();
    println!("boot {}, at generation {}", boots, generation);
    let mut fill = vec![0; 8000];
    let mut filled = 0;
    while store.active_sector_free_space().unwrap() > GENERATION_ROOM + fill.len() {
        fill.fill(filled as u8);
        store.write(FILL, &fill).unwrap();
        filled += 1;
    }
    println!(
        "filled with {} values, {} bytes left",
        filled,
        store.active_sector_free_space().unwrap()
    );
    let started = hermes::time::uptime_millis();
    println!("HERMES-POWER-CUT-WINDOW");
    for _ in 0..ROUNDS {
        generation += 1;
        for key in 0..KEYS {
            store.write(key, &expected(generation, key)).unwrap();
        }
        store.write(GENERATION, &generation.to_le_bytes()).unwrap();
    }
    println!("HERMES-POWER-CUT-DONE");
    println!(
        "{} generations in {} ms",
        ROUNDS,
        hermes::time::uptime_millis() - started
    );
    test::case("every_generation_written_reads_back", || {
        let mut again: Store = Zms::new(flash_map::open("storage").unwrap()).unwrap();
        again.mount().unwrap();
        assert_eq!(check(&mut again), generation);
        let mut buffer = vec![0; 2048];
        for key in 0..KEYS {
            let length = again.read(key, &mut buffer).unwrap();
            assert_eq!(&buffer[..length], &expected(generation, key)[..]);
        }
    });
    test::finish(CASES);
    hermes::exit(hermes::ExitCode::Success)
}

hermes::main!(entry);
