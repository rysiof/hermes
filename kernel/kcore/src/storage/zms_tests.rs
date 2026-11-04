//! The store against a model, against damage, and against losing power: every write and erase of a
//! workload is interrupted in turn, in each of four ways, and what comes back is held to what had been
//! promised. Both on flash that's erased, and on memory that's written in place and never erased, where
//! only cycle counts tell old entries from new.

use super::*;
use crate::storage::FlashGeometry;
use crate::testutil::Rng;
use std::collections::BTreeMap;
use std::vec;
use std::vec::Vec;

/// How an operation is interrupted, in order of how much of it gets done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cut {
    /// None of it happened.
    Nothing,
    /// The first half of it did.
    Half,
    /// All but the end of it did, and the end got random bits of it.
    Torn,
    /// All of it did, and the power went straight after.
    Everything,
}

pub(crate) const CUTS: [Cut; 4] = [Cut::Nothing, Cut::Half, Cut::Torn, Cut::Everything];

/// Flash that keeps to the rules, and can lose power. As NOR flash, it's stricter than the rules: no
/// unit may be programmed twice between erases, unless with what it holds already. As memory that's
/// written in place (`in_place`), a write replaces what's there, and an erase is a mistake.
#[derive(Clone)]
pub(crate) struct PowerFlash {
    pub(crate) memory: Vec<u8>,
    erase_size: usize,
    write_size: usize,
    in_place: bool,
    budget: Option<usize>,
    cut: Cut,
    rng: u64,
    dead: bool,
    pub(crate) operations: usize,
    writes: usize,
    erases: usize,
    erase_counts: Vec<usize>,
}

impl PowerFlash {
    pub(crate) fn new(sectors: usize, erase_size: usize, write_size: usize) -> Self {
        Self {
            memory: vec![0xff; sectors * erase_size],
            erase_size,
            write_size,
            in_place: false,
            budget: None,
            cut: Cut::Nothing,
            rng: 1,
            dead: false,
            operations: 0,
            writes: 0,
            erases: 0,
            erase_counts: vec![0; sectors],
        }
    }

    pub(crate) fn in_place(sectors: usize, sector_size: usize, write_size: usize) -> Self {
        let mut flash = Self::new(sectors, sector_size, write_size);
        flash.in_place = true;
        // What such memory holds before anything's written to it is anything at all.
        let mut rng = Rng::new(0x5252_414d);
        flash.memory.iter_mut().for_each(|byte| *byte = rng.next() as u8);
        flash
    }

    pub(crate) fn arm(&mut self, budget: usize, cut: Cut, seed: u64) {
        self.budget = Some(budget);
        self.cut = cut;
        self.rng = seed | 1;
        self.dead = false;
    }

    pub(crate) fn restore(&mut self) {
        self.budget = None;
        self.dead = false;
    }

    fn random(&mut self) -> u8 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng as u8
    }

    fn cut_now(&mut self) -> bool {
        self.operations += 1;
        match &mut self.budget {
            Some(0) => {
                self.budget = None;
                self.dead = true;
                true
            }
            Some(budget) => {
                *budget -= 1;
                false
            }
            None => false,
        }
    }
}

impl Flash for PowerFlash {
    fn geometry(&self) -> FlashGeometry {
        FlashGeometry {
            size: self.memory.len(),
            erase_size: self.erase_size,
            write_size: self.write_size,
        }
    }

    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        if self.dead {
            return Err(StorageError::Device);
        }
        crate::storage::check_range(offset, buffer.len(), self.memory.len())?;
        buffer.copy_from_slice(&self.memory[offset..offset + buffer.len()]);
        Ok(())
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        if self.dead {
            return Err(StorageError::Device);
        }
        crate::storage::check_range(offset, data.len(), self.memory.len())?;
        assert!(
            offset.is_multiple_of(self.write_size),
            "a write out of line at {}",
            offset
        );
        assert!(
            data.len().is_multiple_of(self.write_size),
            "a write of {} bytes",
            data.len()
        );
        let units = data.len() / self.write_size;
        if !self.in_place {
            for unit in 0..units {
                let at = offset + unit * self.write_size;
                let old = &self.memory[at..at + self.write_size];
                let new = &data[unit * self.write_size..(unit + 1) * self.write_size];
                assert!(
                    old.iter().all(|byte| *byte == 0xff) || old == new,
                    "programmed twice at {}",
                    at
                );
            }
        }
        self.writes += 1;
        if self.cut_now() {
            let (whole, torn) = match self.cut {
                Cut::Nothing => (0, 0),
                Cut::Half => (units / 2, 0),
                Cut::Torn => (units - 1, 1),
                Cut::Everything => (units, 0),
            };
            self.memory[offset..offset + whole * self.write_size].copy_from_slice(&data[..whole * self.write_size]);
            for unit in whole..whole + torn {
                let start = unit * self.write_size;
                for (index, byte) in data[start..start + self.write_size].iter().enumerate() {
                    let noise = self.random();
                    let cell = &mut self.memory[offset + start + index];
                    *cell = if self.in_place {
                        // Each bit is old or new, as it happened to get.
                        *cell & noise | byte & !noise
                    } else {
                        // Only some of the bits that were going to clear have cleared.
                        *cell & (byte | noise)
                    };
                }
            }
            return Err(StorageError::Device);
        }
        self.memory[offset..offset + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        assert!(!self.in_place, "memory written in place is never erased");
        if self.dead {
            return Err(StorageError::Device);
        }
        crate::storage::check_range(offset, length, self.memory.len())?;
        assert!(offset.is_multiple_of(self.erase_size));
        assert!(length.is_multiple_of(self.erase_size));
        self.erases += 1;
        self.erase_counts[offset / self.erase_size] += 1;
        if self.cut_now() {
            match self.cut {
                Cut::Nothing => {}
                Cut::Half => self.memory[offset..offset + length / 2].fill(0xff),
                Cut::Torn => {
                    for index in offset..offset + length {
                        let noise = self.random();
                        self.memory[index] |= noise;
                    }
                }
                Cut::Everything => self.memory[offset..offset + length].fill(0xff),
            }
            return Err(StorageError::Device);
        }
        self.memory[offset..offset + length].fill(0xff);
        Ok(())
    }
}

type Store = Zms<PowerFlash>;

fn options(flash: &PowerFlash) -> Options {
    Options {
        sector_size: flash.erase_size,
        needs_erase: !flash.in_place,
    }
}

fn store(flash: PowerFlash) -> Store {
    let options = options(&flash);
    Zms::with_options(flash, options).unwrap()
}

fn mounted(flash: PowerFlash) -> Store {
    let mut store = store(flash);
    store.mount().unwrap();
    store
}

fn read_value(store: &mut Store, id: Id) -> Result<Option<Vec<u8>>, ZmsError> {
    let mut buffer = vec![0; store.sector_size()];
    match store.read(id, &mut buffer) {
        Ok(length) => Ok(Some(buffer[..length].to_vec())),
        Err(ZmsError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

#[test]
fn values_come_back_small_big_and_empty() {
    let mut store = mounted(PowerFlash::new(4, 1024, 4));
    store.write(1, b"tiny").unwrap();
    store.write(2, b"exactly8").unwrap();
    store.write(3, b"more than eight bytes, so in the data").unwrap();
    store.write(0x8000_0000, &[7; 300]).unwrap();
    assert_eq!(read_value(&mut store, 1).unwrap().unwrap(), b"tiny");
    assert_eq!(read_value(&mut store, 2).unwrap().unwrap(), b"exactly8");
    assert_eq!(
        read_value(&mut store, 3).unwrap().unwrap(),
        b"more than eight bytes, so in the data"
    );
    assert_eq!(read_value(&mut store, 0x8000_0000).unwrap().unwrap(), vec![7; 300]);
    assert_eq!(store.length(3), Ok(37));
    // A short buffer gets what fits.
    let mut short = [0; 4];
    assert_eq!(store.read(3, &mut short), Ok(4));
    assert_eq!(&short, b"more");
    store.delete(1).unwrap();
    assert_eq!(store.read(1, &mut short), Err(ZmsError::NotFound));
    assert_eq!(store.length(99), Err(ZmsError::NotFound));
    // And all of it again from what's on the flash.
    let mut again = mounted(store.release());
    assert_eq!(read_value(&mut again, 1).unwrap(), None);
    assert_eq!(
        read_value(&mut again, 3).unwrap().unwrap(),
        b"more than eight bytes, so in the data"
    );
}

#[test]
fn history_goes_back_and_stops() {
    let mut store = mounted(PowerFlash::new(3, 1024, 4));
    for round in 0..4u8 {
        store.write(5, &[round; 12]).unwrap();
    }
    let mut buffer = [0; 12];
    for back in 0..4 {
        assert_eq!(store.read_hist(5, Some(&mut buffer), back), Ok(12));
        assert_eq!(buffer, [3 - back as u8; 12]);
    }
    assert_eq!(store.read_hist(5, Some(&mut buffer), 4), Err(ZmsError::NotFound));
}

#[test]
fn the_same_value_again_writes_nothing() {
    let mut store = mounted(PowerFlash::new(3, 1024, 4));
    store.write(1, &[9; 40]).unwrap();
    store.write(2, b"ab").unwrap();
    let writes = store.flash_mut().writes;
    store.write(1, &[9; 40]).unwrap();
    store.write(2, b"ab").unwrap();
    store.delete(77).unwrap();
    assert_eq!(store.flash_mut().writes, writes);
    store.delete(2).unwrap();
    let writes = store.flash_mut().writes;
    store.delete(2).unwrap();
    assert_eq!(store.flash_mut().writes, writes);
}

#[test]
fn asking_for_what_cant_be_done() {
    let mut store = store(PowerFlash::new(3, 512, 4));
    assert_eq!(store.write(1, b"x"), Err(ZmsError::NotMounted));
    store.mount().unwrap();
    assert_eq!(store.write(1, &[0; 512 - 5 * 16 + 1]), Err(ZmsError::TooBig));
    store.write(1, &[0; 512 - 5 * 16]).unwrap();
    assert_eq!(store.write(HEAD_ID, b"x"), Err(ZmsError::TooBig));
    assert!(matches!(
        Zms::new(PowerFlash::new(1, 512, 4)),
        Err(ZmsError::BadGeometry)
    ));
    assert!(matches!(
        Zms::new(PowerFlash::new(4, 64, 4)),
        Err(ZmsError::BadGeometry)
    ));
    assert!(matches!(
        Zms::new(PowerFlash::new(4, 512, 64)),
        Err(ZmsError::BadGeometry)
    ));
}

#[test]
fn the_layout_is_zms_s() {
    // An ATE as Zephyr's struct zms_ate has it, with the CRC-8 of the rest first.
    let mut store = mounted(PowerFlash::new(2, 256, 4));
    store.write(0x1234_5678, b"abc").unwrap();
    let memory = &store.flash_mut().memory;
    let empty = &memory[256 - 16..256];
    assert_eq!(empty[1], 1, "a fresh sector's cycle count is one");
    assert_eq!(
        &empty[2..8],
        &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        "length 0xffff and the head ID"
    );
    assert_eq!(&empty[8..12], &1u32.to_le_bytes(), "erased once");
    assert_eq!(&empty[12..16], &[1, 0x42, 0, 0], "version 1, magic 0x42, 32-bit IDs");
    assert_eq!(empty[0], crc8_ccitt(0xff, &empty[1..]));
    // Below the close ATE's place: GC done, then the value.
    let gc_done = &memory[256 - 48..256 - 32];
    assert_eq!(&gc_done[2..8], &[0, 0, 0xff, 0xff, 0xff, 0xff]);
    let value = &memory[256 - 64..256 - 48];
    assert_eq!(value[1], 1);
    assert_eq!(&value[2..4], &3u16.to_le_bytes());
    assert_eq!(&value[4..8], &0x1234_5678u32.to_le_bytes());
    assert_eq!(&value[8..11], b"abc");
    assert_eq!(value[0], crc8_ccitt(0xff, &value[1..]));
    // Zephyr's crc8_ccitt: polynomial 7, most significant bit first.
    assert_eq!(crc8_ccitt(0xff, b"123456789"), 0xfb);
}

#[test]
fn flash_of_zeroes_or_erased_starts_empty() {
    for fill in [0x00, 0xff] {
        let mut flash = PowerFlash::new(4, 512, 4);
        flash.memory.fill(fill);
        let mut store = store(flash);
        store.mount().unwrap();
        assert_eq!(read_value(&mut store, 1).unwrap(), None);
        for round in 0..100u32 {
            store.write(round % 7, &round.to_le_bytes().repeat(5)).unwrap();
        }
        let mut again = mounted(store.release());
        assert_eq!(
            read_value(&mut again, 6).unwrap().unwrap(),
            97u32.to_le_bytes().repeat(5)
        );
    }
}

#[test]
fn what_isnt_zms_is_refused_until_cleared() {
    // Every sector closed, and none with ZMS's magic number.
    let mut flash = PowerFlash::new(2, 256, 4);
    for sector in 0..2 {
        let base = sector * 256;
        let mut empty = Ate::zeroed();
        empty.id = HEAD_ID;
        empty.len = 0xffff;
        empty.cycle = 3;
        empty.seal();
        let mut close = Ate::erased();
        close.id = HEAD_ID;
        close.len = 0;
        close.set_word(0, 256 - 32);
        close.cycle = 3;
        close.seal();
        flash.memory[base + 240..base + 256].copy_from_slice(&empty.to_bytes());
        flash.memory[base + 224..base + 240].copy_from_slice(&close.to_bytes());
    }
    let mut store = store(flash.clone());
    assert_eq!(store.mount(), Err(ZmsError::NotFormatted));
    let mut store = self::store(flash.clone());
    store.mount_force().unwrap();
    store.write(1, b"mine now").unwrap();
    let mut store = self::store(flash);
    store.clear().unwrap();
    store.mount().unwrap();
    assert_eq!(read_value(&mut store, 1).unwrap(), None);
}

#[test]
fn a_damaged_value_is_never_believed() {
    let mut store = mounted(PowerFlash::new(3, 1024, 4));
    store.write(1, &[0x10; 64]).unwrap();
    store.write(1, &[0x11; 64]).unwrap();
    store.write(2, b"old").unwrap();
    store.write(2, b"new").unwrap();
    // A bit of the newer big value's data: it's as if it had never been written.
    store.flash_mut().memory[70] ^= 0x04;
    assert_eq!(read_value(&mut store, 1).unwrap().unwrap(), vec![0x10; 64]);
    store.flash_mut().memory[7] ^= 0x04;
    assert_eq!(read_value(&mut store, 1).unwrap(), None);
    // A bit of the newest ATE for key 2: what's found is the one before.
    let newest = 1024 - 16 * 7;
    assert_eq!(&store.flash_mut().memory[newest + 8..newest + 11], b"new");
    store.flash_mut().memory[newest + 9] ^= 0x10;
    assert_eq!(read_value(&mut store, 2).unwrap().unwrap(), b"old");
    // And an unused byte of a value kept in its ATE, with the CRC-8 made to agree.
    store.flash_mut().memory[newest + 9] ^= 0x10;
    let mut bytes: [u8; ATE_BYTES] = store.flash_mut().memory[newest..newest + 16].try_into().unwrap();
    bytes[13] = 1;
    let mut ate = Ate::from_bytes(&bytes);
    ate.seal();
    store.flash_mut().memory[newest..newest + 16].copy_from_slice(&ate.to_bytes());
    assert_eq!(read_value(&mut store, 2).unwrap().unwrap(), b"old");
}

#[test]
fn every_single_bit_flip_in_an_ate_is_seen() {
    let mut ate = Ate::zeroed();
    ate.id = 77;
    ate.len = 5;
    ate.cycle = 9;
    ate.data[..5].copy_from_slice(b"hello");
    ate.seal();
    let bytes = ate.to_bytes();
    for bit in 0..ATE_BYTES * 8 {
        let mut damaged = bytes;
        damaged[bit / 8] ^= 1 << (bit % 8);
        assert!(!Ate::from_bytes(&damaged).crc_ok(), "bit {}", bit);
    }
}

#[test]
fn a_close_ate_pointing_out_of_its_sector_isnt_followed() {
    let store = mounted(PowerFlash::new(2, 256, 4));
    let mut close = Ate::erased();
    close.id = HEAD_ID;
    close.len = 0;
    close.cycle = 1;
    close.set_word(0, 256 + 16);
    close.seal();
    assert!(!store.close_ate_valid(&close));
    close.set_word(0, 256 - 48);
    close.seal();
    assert!(store.close_ate_valid(&close));
}

/// One step of what an application might do.
#[derive(Clone, Debug)]
enum Step {
    Write(Id, Vec<u8>),
    Delete(Id),
}

const IDS: u64 = 6;

fn workload(sector_size: usize, length: usize, seed: u64) -> Vec<Step> {
    let mut rng = Rng::new(seed);
    let mut last: BTreeMap<Id, Vec<u8>> = BTreeMap::new();
    let largest = sector_size / 4;
    (0..length)
        .map(|number| {
            let id = rng.below(IDS) as Id * 0x1111;
            let step = match rng.below(10) {
                0 | 1 => Step::Delete(id),
                2 => Step::Write(id, last.get(&id).cloned().unwrap_or_else(|| vec![1])),
                3 => Step::Write(
                    id,
                    vec![number as u8 | 1; largest / 2 + rng.below(largest as u64 / 2) as usize],
                ),
                4 | 5 => Step::Write(id, vec![number as u8; 1 + rng.below(8) as usize]),
                _ => {
                    let size = 9 + rng.below(40) as usize;
                    Step::Write(id, (0..size).map(|index| (number + index) as u8 ^ 0x5a).collect())
                }
            };
            if let Step::Write(id, value) = &step {
                last.insert(*id, value.clone());
            }
            step
        })
        .collect()
}

/// Everything promised: what each key held as of the last answer, and what was being done when the
/// power went, for which either outcome is fine.
#[derive(Clone, Default, Debug)]
struct Promised {
    values: BTreeMap<Id, Vec<u8>>,
    in_flight: Option<(Id, Option<Vec<u8>>)>,
}

fn run_steps(store: &mut Store, steps: &[Step], promised: &mut Promised) -> Result<(), ZmsError> {
    for step in steps {
        let (id, value) = match step {
            Step::Write(id, value) => (*id, Some(value.clone())),
            Step::Delete(id) => (*id, None),
        };
        promised.in_flight = Some((id, value.clone()));
        let result = match &value {
            Some(value) => store.write(id, value).map(drop),
            None => store.delete(id),
        };
        match result {
            Ok(()) => {
                match value {
                    Some(value) => promised.values.insert(id, value),
                    None => promised.values.remove(&id),
                };
            }
            Err(ZmsError::NoSpace) => {}
            Err(error) => return Err(error),
        }
        promised.in_flight = None;
    }
    Ok(())
}

fn read_all(store: &mut Store) -> Result<BTreeMap<Id, Vec<u8>>, ZmsError> {
    let mut found = BTreeMap::new();
    for key in 0..IDS as Id {
        if let Some(value) = read_value(store, key * 0x1111)? {
            found.insert(key * 0x1111, value);
        }
    }
    Ok(found)
}

/// What a walk over live values finds is what reading every key finds.
fn check_walk(store: &mut Store, expected: &BTreeMap<Id, Vec<u8>>, context: &str) {
    let mut cursor = store.live().unwrap();
    let mut seen = BTreeMap::new();
    while let Some((id, length)) = store.next_live(&mut cursor).unwrap() {
        assert!(seen.insert(id, length).is_none(), "{}: {} twice in a walk", context, id);
    }
    let lengths: BTreeMap<Id, usize> = expected.iter().map(|(id, value)| (*id, value.len())).collect();
    assert_eq!(seen, lengths, "{}: the walk", context);
}

fn check_promises(store: &mut Store, promised: &Promised, context: &str) -> Promised {
    let found = read_all(store).unwrap_or_else(|error| panic!("{}: {:?}", context, error));
    let mut settled = promised.clone();
    if let Some((id, value)) = &promised.in_flight {
        let actual = found.get(id);
        let old = promised.values.get(id);
        assert!(
            actual == old || actual == value.as_ref(),
            "{}: key {:#x} is neither old {:?} nor new {:?}, but {:?}",
            context,
            id,
            old,
            value,
            actual
        );
        match actual {
            Some(actual) => settled.values.insert(*id, actual.clone()),
            None => settled.values.remove(id),
        };
        settled.in_flight = None;
    }
    assert_eq!(found, settled.values, "{}", context);
    check_walk(store, &found, context);
    settled
}

#[derive(Default, Debug)]
struct Coverage {
    operations: usize,
    writes: usize,
    erases: usize,
    crashes: usize,
    recovery_crashes: usize,
    remounts: usize,
    collections: usize,
}

/// Cuts the power at each operation of mounting what a crash left, and checks what that leaves.
fn cut_every_recovery(flash: &PowerFlash, promised: &Promised, coverage: &mut Coverage, context: &str) {
    let mut measure = store(flash.clone());
    measure.flash_mut().operations = 0;
    measure
        .mount()
        .unwrap_or_else(|error| panic!("{}: {:?}", context, error));
    let operations = measure.flash_mut().operations;
    for budget in 0..operations {
        for cut in CUTS {
            let mut interrupted = store(flash.clone());
            interrupted.flash_mut().arm(budget, cut, budget as u64 * 7 + 3);
            if interrupted.mount().is_ok() {
                // Only reads were left from here on.
                continue;
            }
            coverage.recovery_crashes += 1;
            let mut again = interrupted.release();
            again.restore();
            let mut recovered = store(again);
            recovered
                .mount()
                .unwrap_or_else(|error| panic!("{}, cut in recovery at {} {:?}: {:?}", context, budget, cut, error));
            coverage.remounts += 1;
            check_promises(&mut recovered, promised, context);
        }
    }
}

fn check_after_crash(
    flash: &PowerFlash,
    promised: &Promised,
    follow_up: &[Step],
    coverage: &mut Coverage,
    context: &str,
) {
    let mut recovered = store(flash.clone());
    recovered
        .mount()
        .unwrap_or_else(|error| panic!("{}: {:?}", context, error));
    coverage.remounts += 1;
    let settled = check_promises(&mut recovered, promised, context);
    // It has made up its mind, and doesn't change it on the next look.
    let mut remounted = mounted(recovered.release());
    coverage.remounts += 1;
    let settled = check_promises(&mut remounted, &settled, context);
    cut_every_recovery(flash, promised, coverage, context);
    // And it goes on working, right round the ring.
    let mut going_on = settled;
    for chunk in follow_up.chunks(4) {
        run_steps(&mut remounted, chunk, &mut going_on)
            .unwrap_or_else(|error| panic!("{}: going on: {:?}", context, error));
        check_promises(&mut remounted, &going_on, context);
    }
    let mut last = mounted(remounted.release());
    coverage.remounts += 1;
    check_promises(&mut last, &going_on, context);
}

fn exhaustive(flash: PowerFlash, length: usize, least_collections: usize) {
    let sector_size = flash.erase_size;
    let sectors = flash.memory.len() / sector_size;
    let steps = workload(sector_size, length, 0x007a_6d73 + sector_size as u64);
    let follow_up: Vec<Step> = (0..sectors * sector_size / 48)
        .map(|index| Step::Write((index as u64 % IDS) as Id * 0x1111, vec![index as u8; 20]))
        .collect();
    let fresh = || {
        let mut store = mounted(flash.clone());
        store.flash_mut().operations = 0;
        store.flash_mut().writes = 0;
        store.flash_mut().erases = 0;
        store
    };
    let mut clean = fresh();
    let mut promised = Promised::default();
    run_steps(&mut clean, &steps, &mut promised).unwrap();
    check_promises(&mut clean, &promised, "with nothing wrong");
    let mut coverage = Coverage {
        operations: clean.flash_mut().operations,
        writes: clean.flash_mut().writes,
        erases: clean.flash_mut().erases,
        ..Coverage::default()
    };
    let cycles: u32 = (0..sectors)
        .map(|sector| clean.sector_cycles(sector).unwrap().unwrap_or(0))
        .sum();
    coverage.collections = cycles as usize;
    assert!(
        coverage.collections >= least_collections,
        "only {} sector cycles, which isn't going round enough",
        coverage.collections
    );
    for budget in 0..coverage.operations {
        for (index, cut) in CUTS.iter().enumerate() {
            let mut run = fresh();
            run.flash_mut().arm(budget, *cut, (budget * 4 + index) as u64 + 1);
            let mut promised = Promised::default();
            run_steps(&mut run, &steps, &mut promised).expect_err("the power was meant to go");
            let mut flash = run.release();
            flash.restore();
            coverage.crashes += 1;
            let context = std::format!(
                "{} sectors of {}, by {}{}: operation {} of {}, {:?}",
                sectors,
                sector_size,
                flash.write_size,
                if flash.in_place { ", in place" } else { "" },
                budget,
                coverage.operations,
                cut
            );
            check_after_crash(&flash, &promised, &follow_up, &mut coverage, &context);
        }
    }
    std::println!(
        "zms power loss coverage: {} sectors of {} bytes, written by {}{}: {} operations cut in turn ({} writes, {} erases), each 4 ways, {} sector cycles; {} crashes, {} more in recovery; {} remounts checked",
        sectors,
        sector_size,
        flash.write_size,
        if flash.in_place { ", in place" } else { "" },
        coverage.operations,
        coverage.writes,
        coverage.erases,
        coverage.collections,
        coverage.crashes,
        coverage.recovery_crashes,
        coverage.remounts
    );
    assert_eq!(coverage.crashes, coverage.operations * CUTS.len());
    assert!(coverage.recovery_crashes > 0);
}

#[test]
fn losing_power_at_every_operation_word_writes() {
    exhaustive(PowerFlash::new(3, 512, 4), 120, 12);
}

#[test]
fn losing_power_at_every_operation_byte_writes() {
    exhaustive(PowerFlash::new(4, 512, 1), 120, 12);
}

#[test]
fn losing_power_at_every_operation_big_writes() {
    exhaustive(PowerFlash::new(3, 1024, 16), 120, 8);
}

#[test]
fn losing_power_at_every_operation_with_the_fewest_sectors() {
    exhaustive(PowerFlash::new(2, 512, 4), 100, 8);
}

#[test]
fn losing_power_at_every_operation_written_in_place() {
    exhaustive(PowerFlash::in_place(3, 512, 4), 120, 12);
}

/// The model: any operations, any sizes, with remounts between, on both kinds of memory.
#[test]
fn agrees_with_a_model() {
    for seed in 0..40 {
        let flash = if seed % 2 == 0 {
            PowerFlash::new(3 + seed as usize % 3, 512, [1, 4, 8][seed as usize % 3])
        } else {
            PowerFlash::in_place(3, 512, 4)
        };
        let mut store = mounted(flash);
        let mut model = Promised::default();
        let steps = workload(512, 400, seed);
        let mut rng = Rng::new(seed + 1000);
        for chunk in steps.chunks(20) {
            run_steps(&mut store, chunk, &mut model).unwrap();
            if rng.below(3) == 0 {
                store = mounted(store.release());
            }
            check_promises(&mut store, &model, "the model");
        }
        let free = store.calc_free_space().unwrap();
        assert!(free > 0 && free < 6 * 512, "seed {}: {} free", seed, free);
    }
}

#[test]
fn a_full_store_says_so_and_can_still_delete() {
    let mut store = mounted(PowerFlash::new(3, 512, 4));
    let mut written = 0;
    let mut result = Ok(0);
    for id in 0..100 {
        result = store.write(id, &[id as u8; 100]);
        if result.is_err() {
            break;
        }
        written += 1;
    }
    assert_eq!(result, Err(ZmsError::NoSpace));
    assert!(written >= 4, "only {} fitted", written);
    assert!(store.calc_free_space().unwrap() < 2 * (100 + 16));
    store.delete(0).unwrap();
    store.write(written, &[1; 100]).unwrap();
    for id in 1..=written {
        assert_eq!(read_value(&mut store, id).unwrap().unwrap().len(), 100, "{}", id);
    }
}

#[test]
fn wear_spreads_across_every_sector() {
    let mut store = mounted(PowerFlash::new(6, 512, 4));
    store.write(1000, b"static, and moved along with the rest").unwrap();
    for round in 0..3000u32 {
        store.write(round % 5, &round.to_le_bytes().repeat(4)).unwrap();
    }
    let counts = store.flash_mut().erase_counts.clone();
    let (least, most) = (counts.iter().min().unwrap(), counts.iter().max().unwrap());
    assert!(*least > 20, "{:?}", counts);
    assert!(most - least <= 1, "{:?}", counts);
    for sector in 0..6 {
        assert!(store.sector_cycles(sector).unwrap().unwrap() >= *least as u32);
    }
    assert_eq!(
        read_value(&mut store, 1000).unwrap().unwrap(),
        b"static, and moved along with the rest"
    );
}

#[test]
fn in_place_cycle_counts_keep_old_entries_dead_past_wrapping() {
    // More than 256 cycles of every sector, never erased: only the cycle counts say what's current,
    // and they wrap.
    let mut store = mounted(PowerFlash::in_place(3, 256, 4));
    store.write(9, b"kept all along").unwrap();
    for round in 0..20_000u32 {
        store.write(round % 3, &round.to_le_bytes()).unwrap();
        if round % 500 == 0 {
            store.delete(round % 3).unwrap();
        }
    }
    let mut again = mounted(store.release());
    assert_eq!(read_value(&mut again, 9).unwrap().unwrap(), b"kept all along");
    for id in 0..3 {
        let newest = (0..20_000u32).rev().find(|round| round % 3 == id).unwrap();
        assert_eq!(
            read_value(&mut again, id).unwrap().unwrap(),
            newest.to_le_bytes(),
            "{}",
            id
        );
    }
    assert!(again.sector_cycles(0).unwrap().unwrap() > 300);
    assert_eq!(read_value(&mut again, 3).unwrap(), None);
}
