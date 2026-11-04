//! The swap against flash that loses power: at every write and erase of a swap, in each way an operation
//! can be cut, and again at every operation of the recovery, the next boots have to end with the right
//! images in the right slots, byte for byte, and never anything else to run.

extern crate std;

use super::*;
use crate::image::{Build, signed_len};
use crate::trailer::{Flag, Magic, State};
use hermes_crypto::ed25519::SigningKey;
use std::cell::RefCell;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

const SECTOR: usize = 1024;
const SLOT_SECTORS: usize = 6;
const WRITE: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cut {
    /// None of it happens.
    Nothing,
    /// The first half of it.
    Half,
    /// For a write, all but the last unit, which gets some of its bits; for an erase, noise.
    Torn,
    /// All of it, and the power goes before it's said to be done.
    Whole,
}

const CUTS: [Cut; 4] = [Cut::Nothing, Cut::Half, Cut::Torn, Cut::Whole];

struct Power {
    budget: Option<usize>,
    cut: Cut,
    rng: u64,
    dead: bool,
    operations: usize,
}

impl Power {
    fn random(&mut self) -> u8 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng as u8
    }

    /// Whether this operation is the one that's cut.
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

type Shared = Rc<RefCell<Power>>;

/// One partition's flash, sharing its power with the others.
struct Area {
    memory: Vec<u8>,
    power: Shared,
}

impl Flash for Area {
    fn geometry(&self) -> FlashGeometry {
        FlashGeometry {
            size: self.memory.len(),
            erase_size: SECTOR,
            write_size: WRITE,
        }
    }

    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        if self.power.borrow().dead {
            return Err(StorageError::Device);
        }
        hermes_kcore::storage::check_range(offset, buffer.len(), self.memory.len())?;
        buffer.copy_from_slice(&self.memory[offset..offset + buffer.len()]);
        Ok(())
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        let mut power = self.power.borrow_mut();
        if power.dead {
            return Err(StorageError::Device);
        }
        hermes_kcore::storage::check_range(offset, data.len(), self.memory.len())?;
        assert!(
            offset.is_multiple_of(WRITE) && data.len().is_multiple_of(WRITE),
            "misaligned write at {offset}"
        );
        for (index, unit) in data.chunks(WRITE).enumerate() {
            let at = offset + index * WRITE;
            let old = &self.memory[at..at + WRITE];
            assert!(
                unit.iter().all(|byte| *byte == 0xff) || old.iter().all(|byte| *byte == 0xff),
                "flash programmed twice at {at:#x}"
            );
        }
        let units = data.len() / WRITE;
        let (whole_units, torn) = if power.cut_now() {
            match power.cut {
                Cut::Nothing => (0, false),
                Cut::Half => (units / 2, false),
                Cut::Torn => (units - 1, true),
                Cut::Whole => (units, false),
            }
        } else {
            (units, false)
        };
        let whole = whole_units * WRITE;
        for (target, new) in self.memory[offset..offset + whole].iter_mut().zip(data) {
            *target &= *new;
        }
        if torn {
            for (target, new) in self.memory[offset + whole..offset + whole + WRITE]
                .iter_mut()
                .zip(&data[whole..])
            {
                *target &= new | power.random();
            }
        }
        if power.dead { Err(StorageError::Device) } else { Ok(()) }
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        let mut power = self.power.borrow_mut();
        if power.dead {
            return Err(StorageError::Device);
        }
        hermes_kcore::storage::check_range(offset, length, self.memory.len())?;
        assert!(offset.is_multiple_of(SECTOR) && length.is_multiple_of(SECTOR));
        let region = offset..offset + length;
        if power.cut_now() {
            match power.cut {
                Cut::Nothing => {}
                Cut::Half => self.memory[offset..offset + length / 2].fill(0xff),
                Cut::Torn => {
                    for at in region {
                        self.memory[at] = power.random();
                    }
                }
                Cut::Whole => self.memory[region].fill(0xff),
            }
            return Err(StorageError::Device);
        }
        self.memory[region].fill(0xff);
        Ok(())
    }
}

use hermes_kcore::storage::FlashGeometry;

struct Rig {
    slots: Slots<Area, Area, Area>,
    power: Shared,
}

impl Rig {
    fn new() -> Self {
        let power = Rc::new(RefCell::new(Power {
            budget: None,
            cut: Cut::Nothing,
            rng: 1,
            dead: false,
            operations: 0,
        }));
        let area = |sectors: usize| Area {
            memory: vec![0xff; sectors * SECTOR],
            power: power.clone(),
        };
        Self {
            slots: Slots {
                primary: area(SLOT_SECTORS),
                secondary: area(SLOT_SECTORS),
                scratch: area(3),
            },
            power,
        }
    }

    fn snapshot(&self) -> [Vec<u8>; 3] {
        [
            self.slots.primary.memory.clone(),
            self.slots.secondary.memory.clone(),
            self.slots.scratch.memory.clone(),
        ]
    }

    fn restore(&mut self, [primary, secondary, scratch]: [Vec<u8>; 3]) {
        self.slots.primary.memory = primary;
        self.slots.secondary.memory = secondary;
        self.slots.scratch.memory = scratch;
        self.power_on();
    }

    fn arm(&self, budget: usize, cut: Cut, seed: u64) {
        let mut power = self.power.borrow_mut();
        power.budget = Some(budget);
        power.cut = cut;
        power.rng = seed | 1;
        power.dead = false;
    }

    fn power_on(&self) {
        let mut power = self.power.borrow_mut();
        power.budget = None;
        power.dead = false;
    }

    fn operations(&self) -> usize {
        self.power.borrow().operations
    }

    fn boot(&mut self) -> Result<Decision, BootError> {
        boot_go(&mut self.slots, &config(), &mut |_| {})
    }

    fn boot_with_events(&mut self) -> (Result<Decision, BootError>, Vec<Event>) {
        let mut events = Vec::new();
        let result = boot_go(&mut self.slots, &config(), &mut |event| events.push(event));
        (result, events)
    }

    /// Boots until a boot gets to the end, with the power on.
    fn boot_through(&mut self) -> Decision {
        self.power_on();
        self.boot().expect("a boot with the power on")
    }
}

fn key() -> SigningKey {
    SigningKey::from_seed(&[0x42; 32])
}

fn config() -> Config<'static> {
    static PUBLIC: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    Config {
        public_key: PUBLIC.get_or_init(|| key().public_key()),
        downgrade_prevention: true,
    }
}

/// A signed image of about `length` bytes, its contents from `seed`.
fn image(version: Version, length: usize, seed: u8) -> Vec<u8> {
    let body: Vec<u8> = (0..length)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect();
    let build = Build {
        version,
        load_addr: 0x8000_0000,
        header_size: 32,
        security_counter: None,
        extra_flags: 0,
    };
    let mut out = vec![0; signed_len(body.len(), &build)];
    crate::image::sign(&mut out, &body, &build, &key()).unwrap();
    out
}

const V1: Version = Version::new(1, 0, 0, 0);
const V2: Version = Version::new(2, 0, 0, 0);

/// Where the host puts an image: straight into the flash, as a programmer would.
fn place(area: &mut Area, bytes: &[u8]) {
    area.memory[..bytes.len()].copy_from_slice(bytes);
}

fn request(area: &mut Area, permanent: bool) {
    trailer::write_magic(area).unwrap();
    if permanent {
        trailer::write_image_ok(area).unwrap();
    }
}

fn trailer_of(area: &mut Area) -> State {
    trailer::read(area).unwrap()
}

const ERASED: State = State {
    magic: Magic::Unset,
    image_ok: Flag::Unset,
    copy_done: Flag::Unset,
};

/// Two and a half sectors of version 1 in the primary, and a sector and a half of version 2 in the
/// secondary, asking to be tested or to stay.
fn requested(permanent: bool) -> (Rig, Vec<u8>, Vec<u8>) {
    let mut rig = Rig::new();
    let old = image(V1, SECTOR * 5 / 2, 1);
    let new = image(V2, SECTOR * 3 / 2, 2);
    place(&mut rig.slots.primary, &old);
    place(&mut rig.slots.secondary, &new);
    request(&mut rig.slots.secondary, permanent);
    (rig, old, new)
}

fn holds(area: &Area, bytes: &[u8]) -> bool {
    area.memory[..bytes.len()] == *bytes
}

#[test]
fn nothing_asked_nothing_done() {
    let mut rig = Rig::new();
    let old = image(V1, 3000, 1);
    place(&mut rig.slots.primary, &old);
    let before = rig.snapshot();
    let decision = rig.boot().unwrap();
    assert_eq!(
        decision,
        Decision {
            header: image::read_header(&mut rig.slots.primary).unwrap(),
            swapped: None
        }
    );
    assert_eq!(rig.snapshot(), before, "a boot with nothing to do writes nothing");
}

#[test]
fn an_empty_primary_has_nothing_to_run() {
    let mut rig = Rig::new();
    assert_eq!(rig.boot(), Err(BootError::NoImage(ImageError::NoImage)));
}

#[test]
fn a_test_runs_once_and_goes_back() {
    let (mut rig, old, new) = requested(false);
    let (result, events) = rig.boot_with_events();
    assert_eq!(result.unwrap().swapped, Some(SwapType::Test));
    assert_eq!(events[0], Event::Requested(SwapType::Test));
    assert_eq!(
        events[1],
        Event::Started {
            kind: SwapType::Test,
            sectors: 3,
            seq: 1
        }
    );
    assert_eq!(*events.last().unwrap(), Event::Finished(SwapType::Test));
    assert!(holds(&rig.slots.primary, &new) && holds(&rig.slots.secondary, &old));
    let primary = trailer_of(&mut rig.slots.primary);
    assert_eq!(
        primary,
        State {
            magic: Magic::Good,
            image_ok: Flag::Unset,
            copy_done: Flag::Set
        }
    );
    assert_eq!(trailer_of(&mut rig.slots.secondary), ERASED);
    assert!(!trailer::is_confirmed(&primary));
    // Not confirmed, so the next boot goes back, for good.
    let decision = rig.boot().unwrap();
    assert_eq!(
        (decision.header.version, decision.swapped),
        (V1, Some(SwapType::Revert))
    );
    assert!(holds(&rig.slots.primary, &old) && holds(&rig.slots.secondary, &new));
    assert_eq!(
        trailer_of(&mut rig.slots.primary),
        State {
            magic: Magic::Good,
            image_ok: Flag::Set,
            copy_done: Flag::Set
        }
    );
    assert_eq!(trailer_of(&mut rig.slots.secondary), ERASED);
    let decision = rig.boot().unwrap();
    assert_eq!((decision.header.version, decision.swapped), (V1, None));
    // The two logs were used in turn.
    let geometry = geometry(&rig.slots).unwrap();
    let latest = latest_log(&mut rig.slots.scratch, &geometry).unwrap().unwrap();
    assert_eq!(
        (latest.sector, latest.seq, latest.kind, latest.complete()),
        (LogSector::B, 2, SwapType::Revert, true)
    );
}

#[test]
fn a_confirmed_test_stays() {
    let (mut rig, _, new) = requested(false);
    rig.boot().unwrap();
    trailer::write_image_ok(&mut rig.slots.primary).unwrap();
    assert!(trailer::is_confirmed(&trailer_of(&mut rig.slots.primary)));
    let decision = rig.boot().unwrap();
    assert_eq!((decision.header.version, decision.swapped), (V2, None));
    assert!(holds(&rig.slots.primary, &new));
}

#[test]
fn a_permanent_one_stays_without_being_confirmed() {
    let (mut rig, old, new) = requested(true);
    assert_eq!(rig.boot().unwrap().swapped, Some(SwapType::Perm));
    assert!(holds(&rig.slots.primary, &new) && holds(&rig.slots.secondary, &old));
    assert_eq!(trailer_of(&mut rig.slots.primary).image_ok, Flag::Set);
    assert_eq!(rig.boot().unwrap().swapped, None);
}

#[test]
fn a_secondary_that_is_not_good_is_never_run() {
    let other = SigningKey::from_seed(&[1; 32]);
    type Damage = fn(&mut Vec<u8>);
    let cases: [(&str, Damage, ImageError); 4] = [
        ("changed", |image| image[100] ^= 1, ImageError::BadHash),
        (
            "signature",
            |image| *image.last_mut().unwrap() ^= 1,
            ImageError::BadSignature,
        ),
        ("header", |image| image[8] = 4, ImageError::BadHeader),
        ("magic", |image| image[0] = 0, ImageError::NoImage),
    ];
    for (name, damage, error) in cases {
        let (mut rig, old, mut new) = requested(false);
        damage(&mut new);
        place(&mut rig.slots.secondary, &new);
        let (result, events) = rig.boot_with_events();
        assert_eq!(
            (result.unwrap().header.version, events[1]),
            (V1, Event::Rejected(error)),
            "{name}"
        );
        assert!(holds(&rig.slots.primary, &old), "{name}");
        // And it's not asked for again.
        assert_eq!(trailer_of(&mut rig.slots.secondary), ERASED);
        assert_eq!(rig.boot_with_events().1, vec![Event::Requested(SwapType::None)]);
    }
    // Another key's.
    let (mut rig, _, _) = requested(false);
    let body = vec![9; 2000];
    let build = Build {
        version: V2,
        load_addr: 0x8000_0000,
        header_size: 32,
        security_counter: None,
        extra_flags: 0,
    };
    let mut theirs = vec![0; signed_len(body.len(), &build)];
    crate::image::sign(&mut theirs, &body, &build, &other).unwrap();
    place(&mut rig.slots.secondary, &theirs);
    assert_eq!(rig.boot_with_events().1[1], Event::Rejected(ImageError::UnknownKey));
}

#[test]
fn older_versions_are_refused_when_downgrades_are() {
    let mut rig = Rig::new();
    let old = image(Version::new(1, 4, 0, 0), 1000, 1);
    let older = image(Version::new(1, 3, 9, 99), 1000, 2);
    place(&mut rig.slots.primary, &old);
    place(&mut rig.slots.secondary, &older);
    request(&mut rig.slots.secondary, true);
    let before = rig.snapshot();
    let (result, events) = rig.boot_with_events();
    assert_eq!(events[1], Event::Rejected(ImageError::Downgrade));
    assert_eq!(result.unwrap().header.version, Version::new(1, 4, 0, 0));
    // Allowed, it's taken.
    rig.restore(before);
    let config = Config {
        downgrade_prevention: false,
        ..config()
    };
    let decision = boot_go(&mut rig.slots, &config, &mut |_| {}).unwrap();
    assert_eq!(decision.header.version, Version::new(1, 3, 9, 99));
    // The same version again is no downgrade.
    let mut rig = Rig::new();
    place(&mut rig.slots.primary, &old);
    place(&mut rig.slots.secondary, &image(Version::new(1, 4, 0, 7), 1000, 3));
    request(&mut rig.slots.secondary, true);
    assert_eq!(rig.boot().unwrap().swapped, Some(SwapType::Perm));
}

#[test]
fn a_revert_with_nothing_good_to_go_back_to_stays() {
    let (mut rig, _, _) = requested(false);
    rig.boot().unwrap();
    rig.slots.secondary.memory[50] ^= 1;
    let (result, events) = rig.boot_with_events();
    assert_eq!(events[1], Event::RevertImpossible(ImageError::BadHash));
    assert_eq!(result.unwrap().header.version, V2);
}

#[test]
fn a_first_image_goes_into_an_empty_primary() {
    let mut rig = Rig::new();
    let new = image(V1, 1500, 5);
    place(&mut rig.slots.secondary, &new);
    request(&mut rig.slots.secondary, true);
    let decision = rig.boot().unwrap();
    assert_eq!((decision.header.version, decision.swapped), (V1, Some(SwapType::Perm)));
    assert!(holds(&rig.slots.primary, &new));
}

#[test]
fn noise_in_the_logs_is_no_swap() {
    let mut rig = Rig::new();
    place(&mut rig.slots.primary, &image(V1, 1000, 1));
    let mut seed = 7u8;
    for byte in &mut rig.slots.scratch.memory {
        seed = seed.wrapping_mul(13).wrapping_add(5);
        *byte = seed;
    }
    assert_eq!(
        rig.boot().unwrap(),
        Decision {
            header: image::read_header(&mut rig.slots.primary).unwrap(),
            swapped: None
        }
    );
}

#[test]
fn partitions_that_do_not_fit_together_are_refused() {
    let power = Rig::new().power;
    let area = |sectors: usize| Area {
        memory: vec![0xff; sectors * SECTOR],
        power: power.clone(),
    };
    let mut slots = Slots {
        primary: area(6),
        secondary: area(5),
        scratch: area(3),
    };
    assert_eq!(
        boot_go(&mut slots, &config(), &mut |_| {}).unwrap_err(),
        BootError::Layout
    );
    let mut slots = Slots {
        primary: area(6),
        secondary: area(6),
        scratch: area(2),
    };
    assert_eq!(
        boot_go(&mut slots, &config(), &mut |_| {}).unwrap_err(),
        BootError::Layout
    );
}

/// What a finished swap leaves, whichever way it got there.
struct Expected {
    runs: Version,
    primary: Vec<u8>,
    secondary: Vec<u8>,
    primary_trailer: State,
}

/// The slots as they should be, with what's in the primary signed, and nothing more booted to find out.
fn check_finished(rig: &mut Rig, expected: &Expected, context: &str) {
    rig.power_on();
    assert_eq!(
        image::read_header(&mut rig.slots.primary).unwrap().version,
        expected.runs,
        "{context}: what runs"
    );
    image::validate(
        &mut rig.slots.primary,
        SECTOR * (SLOT_SECTORS - 1),
        config().public_key,
        Body::InSlot,
    )
    .unwrap_or_else(|error| panic!("{context}: what runs isn't signed: {error:?}"));
    assert!(
        holds(&rig.slots.primary, &expected.primary),
        "{context}: the primary's image"
    );
    assert!(
        holds(&rig.slots.secondary, &expected.secondary),
        "{context}: the secondary's image"
    );
    assert_eq!(
        trailer_of(&mut rig.slots.primary),
        expected.primary_trailer,
        "{context}: the primary's trailer"
    );
    assert_eq!(
        trailer_of(&mut rig.slots.secondary),
        ERASED,
        "{context}: the secondary's trailer"
    );
}

fn latest_seq(rig: &mut Rig) -> Option<(u32, SwapType, bool)> {
    let geometry = geometry(&rig.slots).unwrap();
    latest_log(&mut rig.slots.scratch, &geometry)
        .unwrap()
        .map(|log| (log.seq, log.kind, log.complete()))
}

/// Cuts the power at every operation of the boot from `start`, each way, and then at every operation of the
/// recovery too, `double` ways, and boots once with the power on, after which the slots have to be as
/// `expected`. Unless the boot that was cut had finished the swap before the power went, having only the log's
/// last entry to say so: then that boot was the one the swap was for, and the next boot does what a boot after
/// it does, which for a test that's never confirmed is to go back, leaving `then`.
fn cut_everywhere(start: &Rig, expected: &Expected, then: &Expected, double: &[Cut]) -> usize {
    let mut rig = Rig::new();
    rig.restore(start.snapshot());
    let start_seq = latest_seq(&mut rig).map_or(0, |(seq, ..)| seq);
    // What a boot after `rig`'s state ends up with.
    // What a boot after `rig`'s state ends up with: `then` once a swap's log beyond the start is complete,
    // or another one's been started after it.
    let outcome = |rig: &mut Rig| -> &Expected {
        match latest_seq(rig) {
            Some((seq, _, complete)) if seq > start_seq && (complete || seq > start_seq + 1) => then,
            _ => expected,
        }
    };
    let before = rig.operations();
    rig.boot().unwrap();
    let operations = rig.operations() - before;
    check_finished(&mut rig, expected, "uncut");
    let mut runs = 0;
    for at in 0..operations {
        for cut in CUTS {
            rig.restore(start.snapshot());
            rig.arm(at, cut, at as u64 * 31 + cut as u64);
            assert!(rig.boot().is_err(), "cut at {at} {cut:?} wasn't seen");
            let cut_state = rig.snapshot();
            // Recovering, with the power going again at each of its operations.
            rig.power_on();
            let want = outcome(&mut rig);
            let before = rig.operations();
            let decision = rig.boot().unwrap();
            assert_eq!(decision.header.version, want.runs, "cut at {at} {cut:?}");
            let recovery = rig.operations() - before;
            check_finished(&mut rig, want, &std::format!("cut at {at} {cut:?}"));
            runs += 1;
            for again in 0..recovery {
                for second in double {
                    rig.restore(cut_state.clone());
                    rig.arm(again, *second, again as u64 * 7 + 3);
                    assert!(rig.boot().is_err());
                    rig.power_on();
                    let want = outcome(&mut rig);
                    let context = std::format!("cut at {at} {cut:?}, then at {again} {second:?}");
                    let decision = rig.boot().unwrap();
                    assert_eq!(decision.header.version, want.runs, "{context}");
                    check_finished(&mut rig, want, &context);
                    runs += 1;
                }
            }
        }
    }
    runs
}

#[test]
fn a_test_survives_losing_power_anywhere_twice() {
    let (rig, old, new) = requested(false);
    let expected = Expected {
        runs: V2,
        primary: new.clone(),
        secondary: old.clone(),
        primary_trailer: State {
            magic: Magic::Good,
            image_ok: Flag::Unset,
            copy_done: Flag::Set,
        },
    };
    let then = Expected {
        runs: V1,
        primary: old,
        secondary: new,
        primary_trailer: State {
            magic: Magic::Good,
            image_ok: Flag::Set,
            copy_done: Flag::Set,
        },
    };
    let runs = cut_everywhere(&rig, &expected, &then, &CUTS);
    std::println!("test swap: {runs} runs cut short");
    assert!(runs > 1000);
}

#[test]
fn a_permanent_swap_survives_losing_power_anywhere_twice() {
    let (rig, old, new) = requested(true);
    let expected = Expected {
        runs: V2,
        primary: new,
        secondary: old,
        primary_trailer: State {
            magic: Magic::Good,
            image_ok: Flag::Set,
            copy_done: Flag::Set,
        },
    };
    cut_everywhere(&rig, &expected, &expected, &[Cut::Torn, Cut::Whole]);
}

#[test]
fn a_revert_survives_losing_power_anywhere_twice() {
    let (mut rig, old, new) = requested(false);
    rig.boot().unwrap();
    let expected = Expected {
        runs: V1,
        primary: old,
        secondary: new,
        primary_trailer: State {
            magic: Magic::Good,
            image_ok: Flag::Set,
            copy_done: Flag::Set,
        },
    };
    cut_everywhere(&rig, &expected, &expected, &CUTS);
}

#[test]
fn a_rejection_survives_losing_power() {
    let (mut start, old, mut new) = requested(false);
    new[200] ^= 4;
    place(&mut start.slots.secondary, &new);
    for at in 0..2 {
        for cut in CUTS {
            let mut rig = Rig::new();
            rig.restore(start.snapshot());
            rig.arm(at, cut, 9);
            assert!(rig.boot().is_err());
            let decision = rig.boot_through();
            assert_eq!(decision.header.version, V1);
            assert!(holds(&rig.slots.primary, &old));
            // Erased, or noise that asks for nothing.
            assert_ne!(trailer_of(&mut rig.slots.secondary).magic, Magic::Good, "{at} {cut:?}");
        }
    }
}

#[test]
fn resuming_says_where_it_was() {
    let (mut rig, _, _) = requested(false);
    // Through the header, and the first sector's first two steps.
    rig.arm(2 + 2 * 4, Cut::Nothing, 1);
    assert!(rig.boot().is_err());
    rig.power_on();
    let (result, events) = rig.boot_with_events();
    result.unwrap();
    assert_eq!(
        events[0],
        Event::Resumed {
            kind: SwapType::Test,
            sectors: 3,
            seq: 1,
            step: 2,
            steps: 11
        }
    );
    assert_eq!(events[1], Event::Step { step: 2, steps: 11 });
}
