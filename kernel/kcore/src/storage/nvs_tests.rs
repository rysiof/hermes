//! The store against models, against damage, and above all against losing power: every single write
//! and erase of a workload is interrupted in turn, in every way this can imagine, and what comes back
//! afterwards is held up against what had been promised. Those are the tests of `run_every_cut`.

use super::*;
use crate::storage::FlashGeometry;
use crate::testutil::Rng;
use std::collections::{BTreeMap, BTreeSet};
use std::vec;
use std::vec::Vec;

/// How an operation is interrupted, in order of how much of it gets done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cut {
    /// None of it happened.
    Nothing,
    /// The first half of it did.
    Half,
    /// All but the end of it did, and the end got random bits of it.
    Torn,
    /// All of it did, and the power went straight after.
    Everything,
}

const CUTS: [Cut; 4] = [Cut::Nothing, Cut::Half, Cut::Torn, Cut::Everything];

/// Flash that keeps to all of real flash's rules, and can lose power.
///
/// It's stricter than the rules: no piece may be programmed twice between erases, which is what's
/// promised in the store's documentation, and also what some real flash needs.
#[derive(Clone)]
struct PowerFlash {
    memory: Vec<u8>,
    erase_size: usize,
    write_size: usize,
    /// How many more writes and erases go through before the one that's cut.
    budget: Option<usize>,
    cut: Cut,
    rng: u64,
    dead: bool,
    operations: usize,
    writes: usize,
    erases: usize,
    erase_counts: Vec<usize>,
}

impl PowerFlash {
    fn new(sectors: usize, erase_size: usize, write_size: usize) -> Self {
        Self {
            memory: vec![0xff; sectors * erase_size],
            erase_size,
            write_size,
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

    fn arm(&mut self, budget: usize, cut: Cut, seed: u64) {
        self.budget = Some(budget);
        self.cut = cut;
        self.rng = seed | 1;
        self.dead = false;
    }

    /// The power comes back, with no more to go.
    fn restore(&mut self) {
        self.budget = None;
        self.dead = false;
    }

    fn random(&mut self) -> u8 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng as u8
    }

    /// Whether this operation is the one to be cut.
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
        for unit in 0..units {
            let at = offset + unit * self.write_size;
            assert!(
                self.memory[at..at + self.write_size].iter().all(|byte| *byte == 0xff),
                "programmed twice at {}, which isn't what was promised",
                at
            );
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
                    // Only some of the bits that were going to change have changed.
                    let noise = self.random();
                    self.memory[offset + start + index] &= byte | noise;
                }
            }
            return Err(StorageError::Device);
        }
        self.memory[offset..offset + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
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
                    // Bits come up at their own pace.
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

const IDS: usize = 16;

type Store = Nvs<PowerFlash, [u8; 2]>;

fn store(flash: PowerFlash) -> Store {
    Nvs::new(flash, [0; 2]).unwrap()
}

/// Everything that's been promised: what each key held, as of the last answer it got.
#[derive(Clone, Default)]
struct Promised {
    values: BTreeMap<Id, Vec<u8>>,
    /// What's being done right now, if the power should go in the middle of it. Either outcome is fine.
    in_flight: Option<(Id, Option<Vec<u8>>)>,
}

/// One step of what an application might do.
#[derive(Clone, Debug)]
enum Step {
    Write(Id, Vec<u8>),
    Delete(Id),
}

/// Goes round a small ring many times over, with values small and big, keys rewritten and deleted, the
/// same value again, and an empty one. Everything that has to happen to the flash happens in here.
fn workload(max_value: usize, length: usize) -> Vec<Step> {
    let mut rng = Rng::new(0x6e_7673);
    let mut steps = Vec::new();
    let mut last: BTreeMap<Id, Vec<u8>> = BTreeMap::new();
    for number in 0..length {
        let id = rng.below(6) as Id;
        let step = match rng.below(12) {
            0 | 1 => Step::Delete(id),
            2 => Step::Write(id, vec![]),
            3 => Step::Write(id, last.get(&id).cloned().unwrap_or_default()),
            4 => {
                // A big one, which won't fit without a good deal of moving things about.
                let size = max_value / 2 + rng.below(max_value as u64 / 4) as usize;
                Step::Write(id, vec![number as u8 | 1; size])
            }
            _ => {
                let size = 1 + rng.below(max_value.min(24) as u64) as usize;
                Step::Write(id, (0..size).map(|index| (number + index) as u8 ^ 0x5a).collect())
            }
        };
        if let Step::Write(id, value) = &step {
            last.insert(*id, value.clone());
        }
        steps.push(step);
    }
    steps
}

/// Applies steps one by one until they're done or the flash dies, keeping track of what was promised.
fn run_steps(store: &mut Store, steps: &[Step], promised: &mut Promised) -> Result<(), NvsError> {
    for step in steps {
        let (id, value) = match step {
            Step::Write(id, value) => (*id, Some(value.clone())),
            Step::Delete(id) => (*id, None),
        };
        promised.in_flight = Some((id, value.clone()));
        let result = match &value {
            Some(value) => store.write(id, value),
            None => store.delete(id),
        };
        match result {
            Ok(()) => {
                match value {
                    Some(value) => promised.values.insert(id, value),
                    None => promised.values.remove(&id),
                };
            }
            // There's only so much room, which isn't a failure of the store. It changes nothing.
            Err(NvsError::NoSpace) => {}
            Err(error) => return Err(error),
        }
        promised.in_flight = None;
    }
    Ok(())
}

fn read_all(store: &mut Store, promised: &Promised) -> Result<BTreeMap<Id, Vec<u8>>, NvsError> {
    let mut found = BTreeMap::new();
    let mut buffer = vec![0; 8192];
    for id in 0..IDS as Id {
        match store.read(id, &mut buffer) {
            Ok(length) => {
                found.insert(id, buffer[..length].to_vec());
            }
            Err(NvsError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    let _ = promised;
    Ok(found)
}

/// Everything promised is there and right, and for anything in flight it's one of the two outcomes.
/// It returns what the in-flight one came to, so that it can be held to that from now on.
fn check_promises(store: &mut Store, promised: &Promised, context: &str) -> Promised {
    let found = read_all(store, promised).unwrap_or_else(|error| panic!("{}: {:?}", context, error));
    let mut settled = promised.clone();
    if let Some((id, value)) = &promised.in_flight {
        let actual = found.get(id);
        let old = promised.values.get(id);
        assert!(
            actual == old || actual == value.as_ref(),
            "{}: key {} is neither old nor new, which is {:?}",
            context,
            id,
            actual
        );
        match actual {
            Some(actual) => settled.values.insert(*id, actual.clone()),
            None => settled.values.remove(id),
        };
        settled.in_flight = None;
    }
    assert_eq!(found, settled.values, "{}", context);
    settled
}

/// Numbers from a run, for the record and for checking that it covers what it's meant to.
#[derive(Default, Debug, Clone, Copy)]
struct Coverage {
    operations_cut: usize,
    writes_cut: usize,
    erases_cut: usize,
    crashes: usize,
    second_crashes: usize,
    third_crashes: usize,
    remounts: usize,
    rotations: usize,
}

/// Cuts the power in a mount at every operation it does, in every way, and checks each outcome.
fn cut_every_recovery(flash: &PowerFlash, promised: &Promised, coverage: &mut Coverage, context: &str) {
    let mut measure = store(flash.clone());
    measure.flash_mut().operations = 0;
    measure
        .mount_or_format()
        .unwrap_or_else(|error| panic!("{}: {:?}", context, error));
    let operations = measure.flash_mut().operations;
    for budget in 0..operations {
        for cut in CUTS {
            coverage.second_crashes += 1;
            let mut interrupted = store(flash.clone());
            interrupted.flash_mut().arm(budget, cut, budget as u64 * 7 + 3);
            assert!(
                interrupted.mount_or_format().is_err(),
                "{}: it was meant to die",
                context
            );
            let (mut again, _) = interrupted.release();
            again.restore();
            let mut recovered = store(again);
            recovered
                .mount_or_format()
                .unwrap_or_else(|error| panic!("{}, cut in recovery: {:?}", context, error));
            coverage.remounts += 1;
            check_promises(&mut recovered, promised, context);
        }
    }
}

/// One crash in the workload, and everything that's checked after it.
fn check_after_crash(
    flash: &PowerFlash,
    promised: &Promised,
    follow_up: &[Step],
    coverage: &mut Coverage,
    context: &str,
) {
    let mut recovered = store(flash.clone());
    recovered
        .mount_or_format()
        .unwrap_or_else(|error| panic!("{}: {:?}", context, error));
    coverage.remounts += 1;
    assert!(
        !recovered.damaged().unwrap(),
        "{}: losing power looked like damage",
        context
    );
    let settled = check_promises(&mut recovered, promised, context);

    // It has to have made up its mind, and not change it on the next look.
    let (after, _) = recovered.release();
    let mut remounted = store(after.clone());
    remounted.mount_or_format().unwrap();
    coverage.remounts += 1;
    let settled = check_promises(&mut remounted, &settled, context);

    // A crash during the recovery, and a good look at the result.
    cut_every_recovery(flash, promised, coverage, context);

    // It has to go on working, right through a whole turn of the ring with whatever's left behind.
    let mut going_on = settled.clone();
    let mut budgetless = remounted;
    run_steps(&mut budgetless, follow_up, &mut going_on)
        .unwrap_or_else(|error| panic!("{}: going on: {:?}", context, error));
    check_promises(&mut budgetless, &going_on, context);

    // Now again from the same recovered state, but losing power once more at each point of going on,
    // which is what reaches the `Skip` after a torn slot.
    let measure = {
        let mut clone = store(after.clone());
        clone.mount_or_format().unwrap();
        clone.flash_mut().operations = 0;
        let mut promised = settled.clone();
        run_steps(&mut clone, &follow_up[..follow_up.len().min(3)], &mut promised).unwrap();
        clone.flash_mut().operations
    };
    for budget in 0..measure {
        coverage.third_crashes += 1;
        let mut second = store(after.clone());
        second.mount_or_format().unwrap();
        second.flash_mut().arm(budget, Cut::Torn, budget as u64 + 11);
        let mut promised = settled.clone();
        let _ = run_steps(&mut second, &follow_up[..follow_up.len().min(3)], &mut promised);
        let (mut flash_after, _) = second.release();
        flash_after.restore();
        let mut last = store(flash_after);
        last.mount_or_format()
            .unwrap_or_else(|error| panic!("{}: after a second crash: {:?}", context, error));
        coverage.remounts += 1;
        assert!(
            !last.damaged().unwrap(),
            "{}: losing power twice looked like damage",
            context
        );
        let settled = check_promises(&mut last, &promised, context);
        let mut going_on = settled.clone();
        run_steps(&mut last, &follow_up[..follow_up.len().min(4)], &mut going_on)
            .unwrap_or_else(|error| panic!("{}: going on after two: {:?}", context, error));
        check_promises(&mut last, &going_on, context);
    }
}

/// The exhaustive part: for every write and erase of the workload, in turn, and each way of cutting it.
fn run_every_cut(sectors: usize, erase_size: usize, write_size: usize, length: usize) -> Coverage {
    let mut coverage = Coverage::default();
    let new_store = || {
        let mut fresh = store(PowerFlash::new(sectors, erase_size, write_size));
        fresh.format().unwrap();
        fresh
    };
    let max_value = new_store().max_value();
    let steps = workload(max_value, length);
    // Enough to go round the whole ring from anywhere.
    let follow_up: Vec<Step> = (0..(sectors + 1) * erase_size / 56)
        .map(|index| Step::Write((index % IDS) as Id, vec![index as u8; 40.min(max_value)]))
        .collect();

    // Once with nothing wrong, to see how long it takes.
    let mut clean = new_store();
    let start = clean.flash_mut().operations;
    let starting_erases = clean.flash_mut().erases;
    let mut promised = Promised::default();
    run_steps(&mut clean, &steps, &mut promised).unwrap();
    let operations = clean.flash_mut().operations - start;
    coverage.rotations = clean.flash_mut().erases - starting_erases;
    check_promises(&mut clean, &promised, "with nothing wrong");

    for budget in 0..operations {
        for (index, cut) in CUTS.iter().enumerate() {
            let mut run = new_store();
            run.flash_mut().arm(budget, *cut, (budget * 4 + index) as u64 + 1);
            let mut promised = Promised::default();
            run_steps(&mut run, &steps, &mut promised).expect_err("the power was meant to go");
            let (mut flash, _) = run.release();
            flash.restore();
            coverage.crashes += 1;
            let context = std::format!(
                "{} sectors of {}, by {}: operation {} of {}, {:?}",
                sectors,
                erase_size,
                write_size,
                budget,
                operations,
                cut
            );
            check_after_crash(&flash, &promised, &follow_up, &mut coverage, &context);
        }
    }
    coverage.operations_cut = operations;
    coverage
}

/// How much of a workload's operations are of each kind, as they're what's being cut.
fn count_kinds(sectors: usize, erase_size: usize, write_size: usize, length: usize) -> (usize, usize) {
    let mut fresh = store(PowerFlash::new(sectors, erase_size, write_size));
    fresh.format().unwrap();
    let (writes, erases) = (fresh.flash_mut().writes, fresh.flash_mut().erases);
    let max_value = fresh.max_value();
    let steps = workload(max_value, length);
    run_steps(&mut fresh, &steps, &mut Promised::default()).unwrap();
    (fresh.flash_mut().writes - writes, fresh.flash_mut().erases - erases)
}

fn exhaustive(sectors: usize, erase_size: usize, write_size: usize, length: usize, least_erases: usize) {
    let (writes, erases) = count_kinds(sectors, erase_size, write_size, length);
    assert!(
        erases >= least_erases,
        "only {} erases, which isn't going round enough",
        erases
    );
    let mut coverage = run_every_cut(sectors, erase_size, write_size, length);
    coverage.writes_cut = writes;
    coverage.erases_cut = erases;
    std::println!(
        "power loss coverage: {} sectors of {} bytes, written by {}: {} operations cut in turn ({} writes, {} erases), each 4 ways; {} crashes in the workload, {} more in recovery, {} more on going on; {} remounts checked",
        sectors,
        erase_size,
        write_size,
        coverage.operations_cut,
        writes,
        erases,
        coverage.crashes,
        coverage.second_crashes,
        coverage.third_crashes,
        coverage.remounts
    );
    assert_eq!(coverage.crashes, coverage.operations_cut * CUTS.len());
    assert!(coverage.second_crashes > 0);
    assert!(coverage.third_crashes > 0);
}

#[test]
fn losing_power_at_every_operation_byte_writes() {
    exhaustive(4, 256, 1, 250, 40);
}

#[test]
fn losing_power_at_every_operation_word_writes() {
    exhaustive(4, 256, 4, 250, 40);
}

#[test]
fn losing_power_at_every_operation_big_writes() {
    exhaustive(3, 512, 16, 250, 25);
}

#[test]
fn losing_power_at_every_operation_with_the_fewest_sectors() {
    exhaustive(2, 512, 4, 250, 15);
}

/// Losing power while the first format is going on leaves an empty store, however far it got.
#[test]
fn losing_power_during_the_first_format() {
    let mut total = 0;
    for dirty in [false, true] {
        for budget in 0..16 {
            for cut in CUTS {
                let mut flash = PowerFlash::new(4, 256, 4);
                if dirty {
                    flash.memory[100] = 0;
                    flash.memory[700] = 0;
                }
                flash.arm(budget, cut, 5 + budget as u64);
                let mut run = store(flash);
                if run.format().is_ok() {
                    continue;
                }
                total += 1;
                let (mut flash, _) = run.release();
                flash.restore();
                let mut after = store(flash);
                after.mount_or_format().unwrap();
                assert_eq!(after.read(1, &mut [0; 4]), Err(NvsError::NotFound));
                after.write(1, b"ok").unwrap();
                let mut back = [0; 2];
                assert_eq!(after.read(1, &mut back), Ok(2));
                assert_eq!(&back, b"ok");
            }
        }
    }
    assert!(total > 8, "only {} were cut", total);
}

/// A value can say anything, including what a slot says, with a good checksum, anywhere a slot might
/// go. If the power goes before it's committed, and that takes a torn slot to reach past the blank one,
/// none of what it says may ever be believed: not at once, and not after carrying on.
#[test]
fn an_unfinished_value_cant_be_taken_for_slots() {
    let mut nvs = store(PowerFlash::new(4, 256, 4));
    nvs.format().unwrap();
    nvs.write(1, b"x").unwrap();
    nvs.write(2, b"y").unwrap();
    let (data_end, count, seq) = (nvs.target.data_end, nvs.target.count, nvs.target.seq);
    let top = nvs.slot_offset(count).unwrap() + 20;
    // As big as it's allowed to be, which is as close as it gets to the slots.
    let length = top - RESERVED_SLOTS * 20 - data_end;
    let mut value = vec![0xaa; length];
    let mut forged = 0;
    for index in count..count + 12 {
        let Some(at) = nvs.slot_offset(index) else {
            break;
        };
        if at < data_end || at + 20 > data_end + length {
            continue;
        }
        let mut slot = [0xff; 20];
        slot[0] = Kind::Data as u8;
        slot[1] = SLOT_MARK;
        slot[2..4].copy_from_slice(&7u16.to_le_bytes());
        slot[4..8].copy_from_slice(&24u32.to_le_bytes());
        slot[8..12].copy_from_slice(&1u32.to_le_bytes());
        slot[12..16].copy_from_slice(&crc32_update(CRC_START, b"x").to_le_bytes());
        let crc = nvs.slot_crc(seq, at, &slot[..16]);
        slot[16..20].copy_from_slice(&crc.to_le_bytes());
        value[at - data_end..at - data_end + 20].copy_from_slice(&slot);
        forged += 1;
    }
    // What's meant to be right at the edge has been, or this tells nothing.
    assert!(nvs.fits(Kind::Data, length) && !nvs.fits(Kind::Data, length + 4));
    let writes_of_value = length.div_ceil(64);
    nvs.flash_mut().arm(writes_of_value, Cut::Torn, 99);
    assert!(nvs.write(3, &value).is_err());
    let (mut flash, _) = nvs.release();
    flash.restore();
    assert!(forged >= 4, "only {} forged", forged);
    let mut nvs = store(flash);
    nvs.mount().unwrap();
    let mut back = [0; 16];
    assert_eq!(nvs.read(7, &mut back), Err(NvsError::NotFound), "believed at once");
    assert!(!nvs.damaged().unwrap());
    // Deletions need no room for a value, so they go furthest towards what's still lying there.
    nvs.delete(1).unwrap();
    nvs.delete(2).unwrap();
    let (flash, _) = nvs.release();
    let mut nvs = store(flash);
    nvs.mount().unwrap();
    assert_eq!(
        nvs.read(7, &mut back),
        Err(NvsError::NotFound),
        "believed after carrying on"
    );
    assert_eq!(nvs.read(1, &mut back), Err(NvsError::NotFound));
    assert_eq!(nvs.read(2, &mut back), Err(NvsError::NotFound));
    assert!(!nvs.damaged().unwrap());
}

/// Crash after crash after crash at random, with the workload going on from where each left it. It
/// goes much further than the exhaustive runs, which all start from an empty store.
#[test]
fn random_crashes_one_after_another() {
    for (sectors, erase_size, write_size) in [(4, 256, 4), (3, 256, 1), (2, 512, 8), (5, 128, 4)] {
        for seed in 1..=30 {
            let mut rng = Rng::new(seed);
            let mut flash = PowerFlash::new(sectors, erase_size, write_size);
            let mut promised = Promised::default();
            let max_value = store(flash.clone()).max_value();
            let steps = workload(max_value, 400);
            let mut at = 0;
            let mut crashes = 0;
            while at < steps.len() {
                // Short enough to interrupt most things, and long enough to get through any step.
                let budget = if crashes % 8 == 7 {
                    1000
                } else {
                    rng.below(100) as usize
                };
                flash.arm(budget, CUTS[rng.below(4) as usize], rng.next());
                let mut run = store(flash);
                let result = run.mount_or_format();
                let mut stop_at = at;
                let mut result = result;
                if result.is_ok() {
                    // Tell what was fine from what wasn't, a step at a time.
                    while stop_at < steps.len() {
                        result = run_steps(&mut run, &steps[stop_at..=stop_at], &mut promised);
                        if result.is_err() {
                            break;
                        }
                        stop_at += 1;
                    }
                }
                at = stop_at;
                let (mut after, _) = run.release();
                after.restore();
                if result.is_err() {
                    crashes += 1;
                }
                let mut look = store(after);
                look.mount_or_format().unwrap();
                assert!(!look.damaged().unwrap());
                promised = check_promises(&mut look, &promised, "after a random crash");
                let (next, _) = look.release();
                flash = next;
            }
            assert!(crashes > 2, "only {} crashes", crashes);
        }
    }
}

#[test]
fn values_come_back_after_writing_and_remounting() {
    let mut nvs = store(PowerFlash::new(4, 256, 4));
    assert_eq!(nvs.mount(), Err(NvsError::NotFormatted));
    nvs.format().unwrap();
    nvs.write(1, b"one").unwrap();
    nvs.write(2, b"").unwrap();
    nvs.write(3, b"three three").unwrap();
    nvs.write(1, b"uno").unwrap();
    nvs.delete(3).unwrap();
    let mut buffer = [0; 16];
    assert_eq!(nvs.read(1, &mut buffer), Ok(3));
    assert_eq!(&buffer[..3], b"uno");
    assert_eq!(nvs.read(2, &mut buffer), Ok(0));
    assert_eq!(nvs.read(3, &mut buffer), Err(NvsError::NotFound));
    assert_eq!(nvs.read(9, &mut buffer), Err(NvsError::NotFound));
    assert_eq!(nvs.length(1), Ok(3));
    assert_eq!(nvs.length(3), Err(NvsError::NotFound));
    let (flash, _) = nvs.release();
    let mut nvs = store(flash);
    nvs.mount().unwrap();
    assert_eq!(nvs.read(1, &mut buffer), Ok(3));
    assert_eq!(&buffer[..3], b"uno");
    assert_eq!(nvs.read(3, &mut buffer), Err(NvsError::NotFound));
}

#[test]
fn asking_for_what_cant_be_done() {
    let mut nvs = store(PowerFlash::new(4, 256, 4));
    nvs.format().unwrap();
    let max = nvs.max_value();
    assert_eq!(nvs.write(1, &vec![0; max + 1]), Err(NvsError::TooBig));
    nvs.write(1, &vec![7; max]).unwrap();
    let mut small = [0; 4];
    assert_eq!(nvs.read(1, &mut small), Err(NvsError::BufferTooSmall(max)));
    assert_eq!(
        nvs.write(16, b"x"),
        Err(NvsError::IdOutOfRange),
        "two bytes of memory keep track of 16 keys"
    );
    assert_eq!(nvs.delete(16), Err(NvsError::IdOutOfRange));
    assert_eq!(nvs.write(15, b"x"), Ok(()));
}

#[test]
fn flash_of_the_wrong_shape_is_refused() {
    let refused = |flash| matches!(Nvs::new(flash, [0; 2]), Err(NvsError::BadGeometry));
    assert!(refused(PowerFlash::new(1, 256, 4)), "a single sector");
    assert!(refused(PowerFlash::new(4, 64, 4)), "too small for a header and slots");
    assert!(refused(PowerFlash::new(4, 256, 128)), "writes too big for this");
    assert!(refused(PowerFlash::new(4, 256, 3)), "a block not a multiple of a write");
    assert!(!refused(PowerFlash::new(2, 128, 4)));
}

#[test]
fn the_same_value_again_writes_nothing() {
    let mut nvs = store(PowerFlash::new(4, 256, 4));
    nvs.format().unwrap();
    nvs.write(1, b"value").unwrap();
    let writes = nvs.flash_mut().writes;
    nvs.write(1, b"value").unwrap();
    assert_eq!(nvs.flash_mut().writes, writes);
    nvs.write(1, b"VALUE").unwrap();
    assert!(nvs.flash_mut().writes > writes);
    let writes = nvs.flash_mut().writes;
    nvs.delete(2).unwrap();
    assert_eq!(nvs.flash_mut().writes, writes, "there was nothing to delete");
}

#[test]
fn a_full_store_says_so_without_wearing_itself_out() {
    let mut nvs = store(PowerFlash::new(3, 256, 4));
    nvs.format().unwrap();
    let mut id = 0;
    while nvs.write(id, &[id as u8; 40]).is_ok() {
        id += 1;
        assert!(id < IDS as Id);
    }
    assert!(id >= 3);
    let erases = nvs.flash_mut().erases;
    let writes = nvs.flash_mut().writes;
    for _ in 0..50 {
        assert_eq!(nvs.write(id, &[9; 40]), Err(NvsError::NoSpace));
    }
    assert_eq!(nvs.flash_mut().erases, erases, "going round to no purpose");
    assert_eq!(nvs.flash_mut().writes, writes);
    // It's all still there, and making room works.
    let mut back = [0; 40];
    for key in 0..id {
        assert_eq!(nvs.read(key, &mut back), Ok(40));
        assert_eq!(back, [key as u8; 40]);
    }
    nvs.delete(0).unwrap();
    nvs.write(id, &[9; 40]).unwrap();
    assert_eq!(nvs.read(id, &mut back), Ok(40));
}

#[test]
fn what_fits_in_one_sector_always_fits() {
    // However the values and their dead versions lie, one sector's worth of what's live can be written.
    for seed in 1..=100 {
        let mut rng = Rng::new(seed);
        let mut nvs = store(PowerFlash::new(3, 256, 4));
        nvs.format().unwrap();
        let mut sizes: BTreeMap<Id, usize> = BTreeMap::new();
        for _ in 0..500 {
            let id = rng.below(5) as Id;
            let size = rng.below(50) as usize;
            let current: usize = sizes
                .iter()
                .filter(|(k, _)| **k != id)
                .map(|(_, s)| s.next_multiple_of(4) + 20)
                .sum();
            let room = current + size.next_multiple_of(4) + 20 <= nvs.max_value();
            match nvs.write(id, &vec![size as u8; size]) {
                Ok(()) => {
                    sizes.insert(id, size);
                }
                Err(NvsError::NoSpace) => assert!(!room, "seed {}: refused {} bytes with {} live", seed, size, current),
                Err(error) => panic!("{:?}", error),
            }
        }
    }
}

/// The ring goes round in order, so nothing gets erased more than one more time than anything else,
/// whatever's being rewritten and however much is sitting still.
#[test]
fn wear_spreads_across_every_sector() {
    for (sectors, erase_size) in [(2, 512), (4, 256), (7, 256)] {
        let mut nvs = store(PowerFlash::new(sectors, erase_size, 4));
        nvs.format().unwrap();
        // These never change, and have to keep moving for that to work.
        nvs.write(10, b"sits here").unwrap();
        nvs.write(11, b"so does this").unwrap();
        let mut rng = Rng::new(9);
        for _ in 0..20_000 {
            let id = rng.below(2) as Id;
            nvs.write(id, &rng.next().to_le_bytes()).unwrap();
        }
        let counts = nvs.flash_mut().erase_counts.clone();
        let (least, most) = (*counts.iter().min().unwrap(), *counts.iter().max().unwrap());
        assert!(most - least <= 1, "{:?}", counts);
        assert!(least > 10, "{:?}", counts);
        let mut back = [0; 16];
        assert_eq!(nvs.read(10, &mut back), Ok(9));
        assert_eq!(&back[..9], b"sits here");
        assert_eq!(nvs.read(11, &mut back), Ok(12));
    }
}

/// Against a plain map, under random operations and mounts, with the store often nearly full.
#[test]
fn random_operations_match_a_model() {
    for (sectors, erase_size, write_size) in [(2, 256, 1), (3, 256, 4), (4, 128, 2), (4, 1024, 8), (8, 256, 16)] {
        for seed in 1..=40 {
            let mut rng = Rng::new(seed);
            let mut nvs = store(PowerFlash::new(sectors, erase_size, write_size));
            nvs.format().unwrap();
            let mut model: BTreeMap<Id, Vec<u8>> = BTreeMap::new();
            let max = nvs.max_value();
            for step in 0..800 {
                let id = rng.below(IDS as u64) as Id;
                match rng.below(10) {
                    0..=5 => {
                        let size = rng.below((max as u64 / 2).min(60) + 1) as usize;
                        let value: Vec<u8> = (0..size).map(|_| rng.next() as u8).collect();
                        match nvs.write(id, &value) {
                            Ok(()) => {
                                model.insert(id, value);
                            }
                            Err(NvsError::NoSpace) => {}
                            Err(error) => panic!("{:?}", error),
                        }
                    }
                    6 | 7 => match nvs.delete(id) {
                        Ok(()) => {
                            model.remove(&id);
                        }
                        Err(NvsError::NoSpace) => {}
                        Err(error) => panic!("{:?}", error),
                    },
                    8 => {
                        let (flash, _) = store_release(nvs);
                        nvs = store(flash);
                        nvs.mount().unwrap();
                    }
                    _ => {
                        let mut seen = BTreeSet::new();
                        let mut live = nvs.live().unwrap();
                        let mut buffer = vec![0; max];
                        while let Some(found) = nvs.next_live(&mut live).unwrap() {
                            assert!(
                                seen.insert(found.id),
                                "seed {} step {}: key {} twice",
                                seed,
                                step,
                                found.id
                            );
                            let length = nvs.read_found(&found, &mut buffer).unwrap();
                            assert_eq!(model.get(&found.id).map(|v| &v[..]), Some(&buffer[..length]));
                        }
                        assert_eq!(seen.len(), model.len(), "seed {} step {}", seed, step);
                    }
                }
                if step % 16 == 0 {
                    let mut buffer = vec![0; max];
                    for id in 0..IDS as Id {
                        match nvs.read(id, &mut buffer) {
                            Ok(length) => assert_eq!(model.get(&id).map(|v| &v[..]), Some(&buffer[..length])),
                            Err(NvsError::NotFound) => assert!(!model.contains_key(&id)),
                            Err(error) => panic!("{:?}", error),
                        }
                    }
                }
            }
            assert!(!nvs.damaged().unwrap());
        }
    }
}

fn store_release(store: Store) -> (PowerFlash, [u8; 2]) {
    store.release()
}

/// What's read after damage has to be something that key once held, or an error. Never anything else,
/// and it never panics or hangs, wherever the damage is and whatever's done next.
fn check_after_damage(nvs: &mut Store, history: &History, context: &str) {
    let mut buffer = vec![0; 4096];
    for id in 0..IDS as Id {
        match nvs.read(id, &mut buffer) {
            Ok(length) => {
                let known = history.get(&id).is_some_and(|set| set.contains(&buffer[..length]));
                assert!(known, "{}: key {} came back as something it never held", context, id);
            }
            Err(NvsError::NotFound | NvsError::Corrupt | NvsError::NotFormatted) => {}
            Err(error) => panic!("{}: {:?}", context, error),
        }
    }
}

/// Everything each key has ever held.
type History = BTreeMap<Id, BTreeSet<Vec<u8>>>;

fn filled_store(sectors: usize, seed: u64) -> (PowerFlash, History) {
    let mut rng = Rng::new(seed);
    let mut nvs = store(PowerFlash::new(sectors, 256, 4));
    nvs.format().unwrap();
    let mut history = History::new();
    for _ in 0..(40 + rng.below(100)) {
        let id = rng.below(8) as Id;
        let value: Vec<u8> = (0..1 + rng.below(30)).map(|_| rng.next() as u8).collect();
        // That can happen with this much live, in sectors this small, and it's beside the point here.
        if nvs.write(id, &value).is_ok() {
            history.entry(id).or_default().insert(value);
        }
    }
    (nvs.release().0, history)
}

fn use_it_after_damage(flash: PowerFlash, history: &mut History, context: &str) {
    let mut nvs = store(flash);
    if nvs.mount().is_err() {
        // Refusing is fine, and starting over is what's left to do.
        nvs.format().unwrap();
        history.clear();
    }
    check_after_damage(&mut nvs, history, context);
    // It has to be able to go on from wherever it is, whether or not everything was lost.
    for round in 0..40u8 {
        let value = [round; 24];
        match nvs.write(u16::from(round % 8), &value) {
            Ok(()) => {
                history.entry(u16::from(round % 8)).or_default().insert(value.to_vec());
            }
            Err(NvsError::NoSpace | NvsError::Corrupt | NvsError::NotFormatted) => {}
            Err(error) => panic!("{}: {:?}", context, error),
        }
        check_after_damage(&mut nvs, history, context);
    }
}

#[test]
fn bit_flips_anywhere_give_errors_or_old_values() {
    for seed in 1..=300 {
        let (mut flash, mut history) = filled_store(4, seed);
        let mut rng = Rng::new(seed * 3);
        for _ in 0..1 + rng.below(8) {
            let at = rng.below(flash.memory.len() as u64) as usize;
            flash.memory[at] ^= 1 << rng.below(8);
        }
        use_it_after_damage(flash, &mut history, &std::format!("seed {}", seed));
    }
}

#[test]
fn a_value_gone_bad_is_an_error_and_stays_one_through_garbage_collection() {
    let mut nvs = store(PowerFlash::new(4, 256, 4));
    nvs.format().unwrap();
    nvs.write(1, b"will go bad").unwrap();
    nvs.write(2, b"fine").unwrap();
    // The first thing written is right after the first sector's header.
    nvs.flash_mut().memory[24 + 3] ^= 0x10;
    let mut back = [0; 16];
    assert_eq!(nvs.read(1, &mut back), Err(NvsError::Corrupt));
    assert_eq!(nvs.read(2, &mut back), Ok(4));
    // Round the whole ring, and it's still known to be bad, rather than gone or wrong.
    for round in 0..200u16 {
        nvs.write(5, &round.to_le_bytes()).unwrap();
    }
    assert_eq!(nvs.read(1, &mut back), Err(NvsError::Corrupt));
    assert_eq!(nvs.read(2, &mut back), Ok(4));
    // Rewriting it heals it.
    nvs.write(1, b"good again").unwrap();
    assert_eq!(nvs.read(1, &mut back), Ok(10));
}

#[test]
fn a_damaged_slot_means_error_not_an_old_value() {
    let mut nvs = store(PowerFlash::new(4, 256, 4));
    nvs.format().unwrap();
    nvs.write(1, b"old").unwrap();
    nvs.write(1, b"new").unwrap();
    nvs.write(2, b"later").unwrap();
    // Slots grow down from the end of the sector: this is the second, which held the newest of key 1.
    nvs.flash_mut().memory[256 - 2 * 20 + 7] ^= 1;
    let (flash, _) = nvs.release();
    let mut nvs = store(flash);
    nvs.mount().unwrap();
    assert!(nvs.damaged().unwrap());
    let mut back = [0; 16];
    assert_eq!(nvs.read(2, &mut back), Ok(5), "newer than the damage, so still known");
    assert_eq!(
        nvs.read(1, &mut back),
        Err(NvsError::Corrupt),
        "it might have been changed there"
    );
    assert_eq!(
        nvs.read(3, &mut back),
        Err(NvsError::Corrupt),
        "there's no knowing it's not been written"
    );
}

#[test]
fn a_damaged_sector_header_cuts_off_only_what_is_older() {
    let mut nvs = store(PowerFlash::new(4, 256, 4));
    nvs.format().unwrap();
    nvs.write(1, b"in the first sector").unwrap();
    // Fill up that sector and the next, so as to have something older than a sector in the middle.
    let mut round = 0u8;
    while nvs.target.sector != 2 {
        round += 1;
        nvs.write(2, &[round; 40]).unwrap();
    }
    nvs.write(3, b"in the third").unwrap();
    nvs.flash_mut().memory[256 + 1] ^= 1;
    let (flash, _) = nvs.release();
    let mut nvs = store(flash);
    nvs.mount().unwrap();
    assert!(nvs.damaged().unwrap());
    let mut back = [0; 64];
    assert_eq!(nvs.read(3, &mut back), Ok(12));
    assert_eq!(nvs.read(1, &mut back), Err(NvsError::Corrupt));
    assert_eq!(nvs.read(7, &mut back), Err(NvsError::Corrupt));
    // Once that's gone by, what's left is known to be all there is. Rewriting key 2 goes round.
    for round in 0..100u8 {
        nvs.write(2, &[round; 40]).unwrap();
    }
    assert!(!nvs.damaged().unwrap());
    assert_eq!(nvs.read(3, &mut back), Ok(12));
    assert_eq!(
        nvs.read(1, &mut back),
        Err(NvsError::NotFound),
        "lost, and now that's known"
    );
}

#[test]
fn losing_the_slot_that_says_garbage_collection_finished_keeps_the_data() {
    let mut nvs = store(PowerFlash::new(3, 256, 4));
    nvs.format().unwrap();
    let mut round = 0u8;
    while nvs.target.seq < 5 {
        round += 1;
        nvs.write(1, &[round; 40]).unwrap();
    }
    nvs.write(2, b"keep me").unwrap();
    let sector = nvs.target.sector;
    // It's the first slot after the copies. Find it by what it says.
    let mut flipped = false;
    for index in 0..nvs.target.count {
        let offset = nvs.slot_offset(index).unwrap();
        if nvs.flash_mut().memory[sector * 256 + offset] == Kind::GcDone as u8 {
            nvs.flash_mut().memory[sector * 256 + offset + 8] ^= 1;
            flipped = true;
        }
    }
    assert!(flipped);
    let (flash, _) = nvs.release();
    let mut nvs = store(flash);
    nvs.mount().unwrap();
    let mut back = [0; 16];
    assert_eq!(
        nvs.read(2, &mut back),
        Ok(7),
        "it isn't the same as not having finished"
    );
}

/// Whole stretches of garbage: a sector gone, a sector of noise, ones and zeroes in odd places.
#[test]
fn whole_sectors_of_garbage_cause_no_trouble() {
    for seed in 1..=200 {
        let (mut flash, mut history) = filled_store(4, seed);
        let mut rng = Rng::new(seed ^ 0x55);
        let sector = rng.below(4) as usize * 256;
        match rng.below(5) {
            0 => flash.memory[sector..sector + 256].fill(0xff),
            1 => flash.memory[sector..sector + 256].fill(0),
            2 => {
                for byte in &mut flash.memory[sector..sector + 256] {
                    *byte = rng.next() as u8;
                }
            }
            3 => flash.memory.fill(0),
            _ => {
                // Copying a sector over another: good checksums, in the wrong place.
                let other = (sector + 256) % 1024;
                let copy = flash.memory[other..other + 256].to_vec();
                flash.memory[sector..sector + 256].copy_from_slice(&copy);
            }
        }
        use_it_after_damage(flash, &mut history, &std::format!("seed {}", seed));
    }
}

/// Slots with good checksums saying mad things, as anyone could write who's read this file.
#[test]
fn slots_with_good_checksums_and_mad_contents_cause_no_trouble() {
    let (flash, mut history) = filled_store(4, 1);
    let mad: [(u8, u16, u32, u32); 9] = [
        (Kind::Data as u8, 0, 0xffff_fff0, 100),
        (Kind::Data as u8, 0, 24, 0xffff_fff0),
        (Kind::Data as u8, 0, 25, 4),
        (Kind::Data as u8, 0, 1000, 4),
        (Kind::Data as u8, 0xffff, 24, 4),
        (Kind::Tombstone as u8, 1, 24, 4),
        (Kind::GcDone as u8, 1, 24, 4),
        (99, 1, 24, 4),
        (0, 0, 0, 0),
    ];
    for (kind, id, offset, length) in mad {
        for sector in 0..4usize {
            let mut flash = flash.clone();
            let mut nvs = store(flash.clone());
            nvs.mount().unwrap();
            let seq = nvs.read_header(sector).unwrap().unwrap_or(0);
            let chain = nvs.chain(sector, seq).unwrap();
            let Some(at) = nvs.slot_offset(chain.count) else {
                continue;
            };
            let mut bytes = [0xff; 20];
            bytes[0] = kind;
            bytes[1] = SLOT_MARK;
            bytes[2..4].copy_from_slice(&id.to_le_bytes());
            bytes[4..8].copy_from_slice(&offset.to_le_bytes());
            bytes[8..12].copy_from_slice(&length.to_le_bytes());
            bytes[12..16].copy_from_slice(&0u32.to_le_bytes());
            let crc = nvs.slot_crc(seq, at, &bytes[..16]);
            bytes[16..20].copy_from_slice(&crc.to_le_bytes());
            flash.memory[sector * 256 + at..sector * 256 + at + 20].copy_from_slice(&bytes);
            use_it_after_damage(flash, &mut history.clone(), "mad slot");
        }
    }
    history.clear();
}

/// The two highest sequence numbers there can be have nowhere to go, and it should say so.
#[test]
fn a_sequence_number_at_its_limit_is_refused_not_wrapped() {
    let mut flash = PowerFlash::new(4, 256, 4);
    let mut nvs = store(flash.clone());
    nvs.write_header(0, u32::MAX).unwrap();
    flash.memory = nvs.flash_mut().memory.clone();
    let mut nvs = store(flash);
    assert_eq!(nvs.mount(), Err(NvsError::Corrupt));
}

/// A flash that fails, with the power still on, doesn't get to leave things unusable.
#[test]
fn a_failed_write_is_picked_up_from_by_the_next_call() {
    let mut nvs = store(PowerFlash::new(4, 256, 4));
    nvs.format().unwrap();
    nvs.write(1, b"before").unwrap();
    nvs.flash_mut().arm(0, Cut::Torn, 3);
    assert_eq!(nvs.write(1, b"never mind"), Err(NvsError::Flash(StorageError::Device)));
    nvs.flash_mut().restore();
    let mut back = [0; 16];
    assert_eq!(nvs.read(1, &mut back), Ok(6));
    assert_eq!(&back[..6], b"before");
    nvs.write(1, b"after").unwrap();
    assert_eq!(nvs.read(1, &mut back), Ok(5));
    assert_eq!(&back[..5], b"after");
}

#[test]
fn it_checks_for_a_flash_read_failure_rather_than_panicking() {
    let mut nvs = store(PowerFlash::new(4, 256, 4));
    nvs.format().unwrap();
    nvs.write(1, b"x").unwrap();
    nvs.flash_mut().dead = true;
    assert_eq!(nvs.read(1, &mut [0; 4]), Err(NvsError::Flash(StorageError::Device)));
    assert_eq!(nvs.write(1, b"x"), Err(NvsError::Flash(StorageError::Device)));
    assert_eq!(nvs.mount(), Err(NvsError::Flash(StorageError::Device)));
}
