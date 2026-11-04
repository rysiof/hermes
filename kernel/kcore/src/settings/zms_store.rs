//! Settings kept in a ZMS store, as Zephyr's `settings_zms` keeps them, so that a read goes straight to
//! its value rather than walking everything. A key's MurmurHash3 names three ZMS entries:
//!
//! | ZMS ID | Holds |
//! |---|---|
//! | `1 h29..h5 c4..c1 0` | The key itself, for telling collisions apart |
//! | the same, plus `0x4000_0000` | Its value |
//! | the same as the key's, with bit 0 set | A node of a list of every key: the IDs of the nodes before and after |
//!
//! where `h` is the hash's bits 29 to 5 and `c` a collision number, the first of 0 to 15 that's free or
//! already this key's. The list starts at `0x8000_0000`, and is what loading follows. Saving writes the
//! value, then the new node, then the old last node pointing to it, then the key, so that losing power
//! leaves a value nothing names, which is overwritten when the key's next saved, or a node with no key
//! or no value, which loading deletes. Deleting goes the other way: key, value, then the node unlinked.
//!
//! An empty value is a deletion here, as in Zephyr's, since ZMS stores nothing for one.

use super::{MAX_KEY, SettingsError, check_key};
use crate::storage::Flash;
use crate::storage::zms::{Id, Zms, ZmsError};

const LL_HEAD: Id = 0x8000_0000;
const DATA_OFFSET: Id = 0x4000_0000;
const COLLISION_BITS: u32 = 4;
const HASH_MASK: Id = genmask(29, COLLISION_BITS + 1);
const COLLISIONS_MASK: Id = genmask(COLLISION_BITS, 1);
const HASH_TOTAL_MASK: Id = genmask(29, 1);
const MAX_COLLISIONS: u32 = (1 << COLLISION_BITS) - 1;

const fn genmask(high: u32, low: u32) -> Id {
    (u32::MAX >> (31 - high)) & !((1 << low) - 1)
}

fn ll_node(name: Id) -> Id {
    name | 1
}

fn name_of_node(node: Id) -> Id {
    node & !1
}

fn data_of_name(name: Id) -> Id {
    name + DATA_OFFSET
}

fn with_collision(hash: Id, number: u32) -> Id {
    hash & !COLLISIONS_MASK | (number << 1) & COLLISIONS_MASK
}

fn collision_of(id: Id) -> u32 {
    (id & COLLISIONS_MASK) >> 1
}

fn name_of_hash(hash: Id) -> Id {
    hash & HASH_TOTAL_MASK | 1 << 31
}

impl From<ZmsError> for SettingsError {
    fn from(error: ZmsError) -> Self {
        match error {
            ZmsError::NotFound => Self::NotFound,
            ZmsError::Corrupt | ZmsError::Damaged => Self::Corrupt,
            ZmsError::NoSpace => Self::NoSpace,
            ZmsError::TooBig => Self::ValueTooLong,
            ZmsError::Flash(_)
            | ZmsError::NotFormatted
            | ZmsError::UnsupportedVersion
            | ZmsError::BadGeometry
            | ZmsError::NotMounted => Self::Storage,
        }
    }
}

/// A node of the list of keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Node {
    previous: Id,
    next: Id,
}

impl Node {
    fn to_bytes(self) -> [u8; 8] {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&self.previous.to_le_bytes());
        bytes[4..].copy_from_slice(&self.next.to_le_bytes());
        bytes
    }
}

/// Settings on a ZMS store. `VALUE` is the longest value that can be handled, which goes on the stack
/// when loading.
pub struct ZmsSettings<F: Flash, const VALUE: usize> {
    store: Zms<F>,
    hash: fn(&[u8]) -> u32,
    last: Id,
    second_to_last: Id,
    collisions: u32,
}

/// Zephyr's `sys_hash32` by default.
fn murmur3(name: &[u8]) -> u32 {
    crate::hash::murmur3_32(name, 0)
}

impl<F: Flash, const VALUE: usize> ZmsSettings<F, VALUE> {
    /// Mounts the store, and if there's nothing on it that makes sense, starts it, as a partition given
    /// to settings is theirs. Then finds the end of the list of keys, mending what losing power left.
    pub fn new(store: Zms<F>) -> Result<Self, SettingsError> {
        Self::with_hash(store, murmur3)
    }

    /// As [`ZmsSettings::new`], with another hash: for tests of what happens when keys collide.
    pub fn with_hash(store: Zms<F>, hash: fn(&[u8]) -> u32) -> Result<Self, SettingsError> {
        Self::try_open(store, hash).map_err(|(_, error)| error)
    }

    /// As [`ZmsSettings::with_hash`], giving the store back if it fails.
    fn try_open(mut store: Zms<F>, hash: fn(&[u8]) -> u32) -> Result<Self, (Zms<F>, SettingsError)> {
        if let Err(error) = store.mount_force() {
            return Err((store, error.into()));
        }
        let mut settings = Self {
            store,
            hash,
            last: 0,
            second_to_last: 0,
            collisions: 0,
        };
        match settings.find_last() {
            Ok(()) => Ok(settings),
            Err(error) => Err((settings.store, error)),
        }
    }

    /// Gives the store back.
    pub fn into_store(self) -> Zms<F> {
        self.store
    }

    fn read_node(&mut self, id: Id) -> Result<Option<Node>, SettingsError> {
        let mut bytes = [0; 8];
        match self.store.read(id, &mut bytes) {
            Ok(8) => Ok(Some(Node {
                previous: u32::from_le_bytes(bytes[..4].try_into().unwrap()),
                next: u32::from_le_bytes(bytes[4..].try_into().unwrap()),
            })),
            // Not a node at all: as good as missing.
            Ok(_) | Err(ZmsError::NotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn write_node(&mut self, id: Id, node: Node) -> Result<(), SettingsError> {
        self.store.write(id, &node.to_bytes())?;
        Ok(())
    }

    /// Walks the list to its end, mending it where losing power broke it: a missing node ends it at
    /// the last good one, and a node whose `previous` isn't the one before it was being unlinked.
    fn find_last(&mut self) -> Result<(), SettingsError> {
        let mut at = LL_HEAD;
        let mut previous = 0;
        self.collisions = 0;
        loop {
            let Some(mut node) = self.read_node(at)? else {
                if at == LL_HEAD {
                    self.write_node(LL_HEAD, Node { previous: 0, next: 0 })?;
                    self.last = LL_HEAD;
                    self.second_to_last = 0;
                } else {
                    let end = Node {
                        previous: self.second_to_last,
                        next: 0,
                    };
                    self.write_node(self.last, end)?;
                }
                return Ok(());
            };
            if node.previous != previous {
                self.store.delete(node.previous)?;
                node.previous = previous;
                self.write_node(at, node)?;
            }
            previous = at;
            self.collisions = self.collisions.max(collision_of(at));
            self.last = at;
            self.second_to_last = node.previous;
            if node.next == 0 {
                return Ok(());
            }
            at = node.next;
        }
    }

    /// Reads a key's name entry, if it is one: the key it holds.
    fn read_name<'b>(&mut self, id: Id, buffer: &'b mut [u8; MAX_KEY]) -> Result<Option<&'b [u8]>, SettingsError> {
        match self.store.read_hist(id, Some(&mut buffer[..]), 0) {
            Ok(length) if length > 0 && length <= MAX_KEY => Ok(Some(&buffer[..length])),
            Ok(_) | Err(ZmsError::NotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The name ID a key is kept under, if it is.
    fn find(&mut self, key: &str) -> Result<Option<Id>, SettingsError> {
        let hash = (self.hash)(key.as_bytes()) & HASH_MASK;
        let mut name = [0; MAX_KEY];
        for number in 0..=self.collisions {
            let id = name_of_hash(with_collision(hash, number));
            if self.read_name(id, &mut name)? == Some(key.as_bytes()) {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Takes a node out of the list, joining up the ones either side.
    fn unlink(&mut self, name: Id) -> Result<(), SettingsError> {
        let Some(node) = self.read_node(ll_node(name))? else {
            return Ok(());
        };
        if node.previous != 0 {
            let Some(mut before) = self.read_node(node.previous)? else {
                return Err(SettingsError::Corrupt);
            };
            if node.next == 0 {
                self.second_to_last = before.previous;
            }
            before.next = node.next;
            self.write_node(node.previous, before)?;
        }
        self.store.delete(ll_node(name))?;
        if node.next != 0 {
            let Some(mut after) = self.read_node(node.next)? else {
                return Err(SettingsError::Corrupt);
            };
            after.previous = node.previous;
            self.write_node(node.next, after)?;
            if after.next == 0 {
                self.second_to_last = node.previous;
            }
        } else {
            self.last = node.previous;
        }
        Ok(())
    }

    fn remove(&mut self, name: Id) -> Result<(), SettingsError> {
        self.store.delete(name)?;
        self.store.delete(data_of_name(name))?;
        self.unlink(name)
    }

    /// Saves a setting, replacing what was there. Once this returns it's kept, and if the power goes
    /// first, either the old or the new one is found, and nothing in between. An empty value deletes it.
    pub fn save(&mut self, key: &str, value: &[u8]) -> Result<(), SettingsError> {
        check_key(key)?;
        if value.len() > VALUE {
            return Err(SettingsError::ValueTooLong);
        }
        let hash = (self.hash)(key.as_bytes()) & HASH_MASK | 1 << 31;
        let mut name = [0; MAX_KEY];
        let mut first_free = None;
        let mut taken = 0;
        let mut existing = None;
        for number in 0..=self.collisions {
            let id = with_collision(hash, number);
            match self.read_name(id, &mut name)? {
                None => {
                    first_free.get_or_insert(id);
                }
                Some(found) if found == key.as_bytes() => {
                    existing = Some(id);
                    break;
                }
                Some(_) => taken += 1,
            }
        }
        let id = match (existing, first_free) {
            (Some(id), _) => id,
            (None, Some(id)) => id,
            (None, None) => {
                if taken > MAX_COLLISIONS {
                    return Err(SettingsError::NoSpace);
                }
                self.collisions = taken;
                with_collision(hash, taken)
            }
        };
        if value.is_empty() {
            return match existing {
                Some(id) => self.remove(id),
                None => Ok(()),
            };
        }
        self.store.write(data_of_name(id), value)?;
        if existing.is_none() {
            if self.last < LL_HEAD {
                self.find_last()?;
            }
            let node = Node {
                previous: self.last,
                next: 0,
            };
            self.write_node(ll_node(id), node)?;
            let before = Node {
                previous: self.second_to_last,
                next: ll_node(id),
            };
            self.write_node(self.last, before)?;
            self.second_to_last = self.last;
            self.last = ll_node(id);
            self.store.write(id, key.as_bytes())?;
        }
        Ok(())
    }

    /// Removes a setting. Not there to start with is fine.
    pub fn delete(&mut self, key: &str) -> Result<(), SettingsError> {
        self.save(key, &[])
    }

    /// Reads a setting's value, and returns how long it is.
    pub fn read(&mut self, key: &str, buffer: &mut [u8]) -> Result<usize, SettingsError> {
        check_key(key)?;
        let Some(name) = self.find(key)? else {
            return Err(SettingsError::NotFound);
        };
        let length = self.store.length(data_of_name(name))?;
        if length > buffer.len() {
            return Err(SettingsError::BufferTooSmall(length));
        }
        self.store.read(data_of_name(name), buffer)?;
        Ok(length)
    }

    /// Goes through every setting, in the order they were first saved, deleting what losing power left
    /// half made.
    pub fn for_each(&mut self, mut visit: impl FnMut(&str, &[u8])) -> Result<(), SettingsError> {
        let mut value = [0; VALUE];
        let mut name = [0; MAX_KEY];
        let Some(head) = self.read_node(LL_HEAD)? else {
            return Ok(());
        };
        let mut at = head.next;
        while at != 0 {
            let Some(node) = self.read_node(at)? else {
                return Err(SettingsError::Corrupt);
            };
            let key_id = name_of_node(at);
            let key_length = self.read_name(key_id, &mut name)?.map(<[u8]>::len);
            let length = match self.store.length(data_of_name(key_id)) {
                Ok(length) => Some(length),
                Err(ZmsError::NotFound) => None,
                Err(error) => return Err(error.into()),
            };
            match (key_length, length) {
                (Some(key_length), Some(length)) if length <= VALUE => {
                    let length = self.store.read(data_of_name(key_id), &mut value)?;
                    if let Ok(key) = core::str::from_utf8(&name[..key_length])
                        && check_key(key).is_ok()
                    {
                        visit(key, &value[..length]);
                    }
                }
                // Too long to have been saved through this; left alone.
                (Some(_), Some(_)) => {}
                _ => self.remove(key_id)?,
            }
            at = node.next;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::zms::Options;
    use crate::storage::zms::tests::{CUTS, PowerFlash};
    use crate::testutil::Rng;
    use std::collections::BTreeMap;
    use std::string::{String, ToString};
    use std::vec;
    use std::vec::Vec;

    type Settings = ZmsSettings<PowerFlash, 128>;

    fn zms(flash: PowerFlash) -> Zms<PowerFlash> {
        let sector_size = flash.geometry().erase_size;
        Zms::with_options(
            flash,
            Options {
                sector_size,
                needs_erase: true,
            },
        )
        .unwrap()
    }

    fn settings(flash: PowerFlash, hash: fn(&[u8]) -> u32) -> Settings {
        ZmsSettings::with_hash(zms(flash), hash).unwrap()
    }

    fn all(store: &mut Settings) -> BTreeMap<String, Vec<u8>> {
        let mut found = BTreeMap::new();
        store
            .for_each(|key, value| {
                assert!(found.insert(key.to_string(), value.to_vec()).is_none(), "{} twice", key);
            })
            .unwrap();
        found
    }

    /// Everything collides at first, and keys then differ only in a few bits.
    fn colliding(name: &[u8]) -> u32 {
        u32::from(1 + name.len() as u8 % 2) << 5
    }

    #[test]
    fn the_ids_are_zephyrs() {
        assert_eq!(HASH_MASK, 0x3fff_ffe0);
        assert_eq!(COLLISIONS_MASK, 0x1e);
        assert_eq!(HASH_TOTAL_MASK, 0x3fff_fffe);
        let hash = murmur3(b"net/ip") & HASH_MASK | 1 << 31;
        let mut store = settings(PowerFlash::new(3, 1024, 4), murmur3);
        store.save("net/ip", b"10.0.0.1").unwrap();
        let mut zms = store.into_store();
        let mut buffer = [0; 16];
        assert_eq!(zms.read(hash, &mut buffer), Ok(6));
        assert_eq!(&buffer[..6], b"net/ip");
        assert_eq!(zms.read(hash + DATA_OFFSET, &mut buffer), Ok(8));
        assert_eq!(&buffer[..8], b"10.0.0.1");
        assert_eq!(zms.read(hash | 1, &mut buffer), Ok(8));
        assert_eq!(
            buffer[..8],
            Node {
                previous: LL_HEAD,
                next: 0
            }
            .to_bytes()
        );
        assert_eq!(zms.read(LL_HEAD, &mut buffer), Ok(8));
        assert_eq!(
            buffer[..8],
            Node {
                previous: 0,
                next: hash | 1
            }
            .to_bytes()
        );
    }

    #[test]
    fn saving_reading_and_deleting() {
        for hash in [murmur3 as fn(&[u8]) -> u32, colliding] {
            let mut store = settings(PowerFlash::new(3, 1024, 4), hash);
            let mut buffer = [0; 32];
            assert_eq!(store.read("net/ip", &mut buffer), Err(SettingsError::NotFound));
            store.save("net/ip", b"10.0.0.1").unwrap();
            store.save("net/mask", b"255.0.0.0").unwrap();
            store.save("a", b"1").unwrap();
            store.save("bb", b"2").unwrap();
            assert_eq!(store.read("net/ip", &mut buffer), Ok(8));
            assert_eq!(&buffer[..8], b"10.0.0.1");
            store.save("net/ip", b"10.0.0.2").unwrap();
            assert_eq!(store.read("net/ip", &mut buffer), Ok(8));
            assert_eq!(&buffer[..8], b"10.0.0.2");
            assert_eq!(store.read("net/ip", &mut [0; 2]), Err(SettingsError::BufferTooSmall(8)));
            store.delete("net/mask").unwrap();
            store.delete("never/was").unwrap();
            assert_eq!(store.read("net/mask", &mut buffer), Err(SettingsError::NotFound));
            let expected: BTreeMap<String, Vec<u8>> = [("a", &b"1"[..]), ("bb", b"2"), ("net/ip", b"10.0.0.2")]
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_vec()))
                .collect();
            assert_eq!(all(&mut store), expected);
            // And again from what's on the flash.
            let mut again = settings(store.into_store().release(), hash);
            assert_eq!(all(&mut again), expected);
            assert_eq!(again.read("net/ip", &mut buffer), Ok(8));
            // A deleted one's place is taken again.
            again.save("net/mask", b"x").unwrap();
            assert_eq!(again.read("net/mask", &mut buffer), Ok(1));
            assert_eq!(all(&mut again).len(), 4);
        }
    }

    #[test]
    fn collisions_go_up_to_sixteen_and_no_further() {
        let mut store = settings(PowerFlash::new(4, 2048, 4), |_| 1 << 5);
        for number in 0..16 {
            store.save(&std::format!("k{}", number), &[number as u8]).unwrap();
        }
        assert_eq!(store.save("one/too/many", b"x"), Err(SettingsError::NoSpace));
        let mut buffer = [0; 4];
        for number in 0..16 {
            assert_eq!(store.read(&std::format!("k{}", number), &mut buffer), Ok(1));
            assert_eq!(buffer[0], number as u8);
        }
        // How far collisions have gone is found again from the list.
        let mut again = settings(store.into_store().release(), |_| 1 << 5);
        assert_eq!(again.read("k15", &mut buffer), Ok(1));
        again.delete("k3").unwrap();
        again.save("one/too/many", b"y").unwrap();
        assert_eq!(again.read("one/too/many", &mut buffer), Ok(1));
        assert_eq!(all(&mut again).len(), 16);
    }

    #[derive(Clone, Debug)]
    enum Step {
        Save(String, Vec<u8>),
        Delete(String),
    }

    fn workload(length: usize, seed: u64) -> Vec<Step> {
        let mut rng = Rng::new(seed);
        let keys = ["a", "b/c", "net/ip", "net/mask", "zz", "long/key/here"];
        (0..length)
            .map(|number| {
                let key = keys[rng.below(keys.len() as u64) as usize].to_string();
                if rng.below(4) == 0 {
                    Step::Delete(key)
                } else {
                    Step::Save(key, vec![number as u8 | 1; 1 + rng.below(30) as usize])
                }
            })
            .collect()
    }

    #[derive(Clone, Default, Debug)]
    struct Promised {
        values: BTreeMap<String, Vec<u8>>,
        in_flight: Option<(String, Option<Vec<u8>>)>,
    }

    fn run(store: &mut Settings, steps: &[Step], promised: &mut Promised) -> Result<(), SettingsError> {
        for step in steps {
            let (key, value) = match step {
                Step::Save(key, value) => (key.clone(), Some(value.clone())),
                Step::Delete(key) => (key.clone(), None),
            };
            promised.in_flight = Some((key.clone(), value.clone()));
            match &value {
                Some(value) => store.save(&key, value)?,
                None => store.delete(&key)?,
            }
            match value {
                Some(value) => promised.values.insert(key, value),
                None => promised.values.remove(&key),
            };
            promised.in_flight = None;
        }
        Ok(())
    }

    fn check(store: &mut Settings, promised: &Promised, context: &str) -> Promised {
        let found = all(store);
        let mut settled = promised.clone();
        if let Some((key, value)) = &promised.in_flight {
            let actual = found.get(key);
            assert!(
                actual == promised.values.get(key) || actual == value.as_ref(),
                "{}: {} is neither old nor new: {:?}",
                context,
                key,
                actual
            );
            match actual {
                Some(actual) => settled.values.insert(key.clone(), actual.clone()),
                None => settled.values.remove(key),
            };
            settled.in_flight = None;
        }
        assert_eq!(found, settled.values, "{}", context);
        let mut buffer = [0; 128];
        for (key, value) in &settled.values {
            assert_eq!(store.read(key, &mut buffer), Ok(value.len()), "{}: {}", context, key);
            assert_eq!(&buffer[..value.len()], &value[..], "{}: {}", context, key);
        }
        settled
    }

    /// Every write and erase of saving and deleting, and of the mending after, cut in turn.
    fn exhaustive(hash: fn(&[u8]) -> u32) -> (usize, usize) {
        let flash = PowerFlash::new(3, 1024, 4);
        let steps = workload(60, 77);
        let follow_up = workload(40, 78);
        let mut clean = settings(flash.clone(), hash);
        let start = clean.store.flash_mut().operations;
        let mut promised = Promised::default();
        run(&mut clean, &steps, &mut promised).unwrap();
        check(&mut clean, &promised, "with nothing wrong");
        let operations = clean.store.flash_mut().operations - start;
        let mut remounts = 0;
        for budget in 0..operations {
            for (index, cut) in CUTS.iter().enumerate() {
                let mut store = settings(flash.clone(), hash);
                store
                    .store
                    .flash_mut()
                    .arm(budget, *cut, (budget * 4 + index) as u64 + 9);
                let mut promised = Promised::default();
                run(&mut store, &steps, &mut promised).expect_err("the power was meant to go");
                let mut cut_flash = store.into_store().release();
                cut_flash.restore();
                let context = std::format!("operation {} of {}, {:?}", budget, operations, cut);
                // The mending itself loses power too, at each of its first operations.
                for second in 0..8 {
                    let mut again = zms(cut_flash.clone());
                    again.flash_mut().arm(second, *cut, second as u64 + 5);
                    let mut twice = match ZmsSettings::<PowerFlash, 128>::try_open(again, hash) {
                        Ok(mut opened) => {
                            if opened.for_each(|_, _| {}).is_ok() {
                                // Done before the power went.
                                break;
                            }
                            opened.into_store().release()
                        }
                        Err((store, _)) => store.release(),
                    };
                    twice.restore();
                    let mut recovered = settings(twice, hash);
                    remounts += 1;
                    check(
                        &mut recovered,
                        &promised,
                        &std::format!("{}, and at {} of mending", context, second),
                    );
                }
                let mut recovered = settings(cut_flash, hash);
                remounts += 1;
                let mut settled = check(&mut recovered, &promised, &context);
                run(&mut recovered, &follow_up, &mut settled)
                    .unwrap_or_else(|error| panic!("{}: going on: {:?}", context, error));
                check(&mut recovered, &settled, &context);
                let mut last = settings(recovered.into_store().release(), hash);
                check(&mut last, &settled, &context);
            }
        }
        (operations, remounts)
    }

    #[test]
    fn losing_power_while_saving() {
        let (operations, remounts) = exhaustive(murmur3);
        std::println!(
            "settings on zms: {} operations cut in turn, each 4 ways, {} recoveries checked",
            operations,
            remounts
        );
        assert!(operations > 200);
    }

    #[test]
    fn losing_power_while_saving_keys_that_collide() {
        let (operations, _) = exhaustive(colliding);
        assert!(operations > 200);
    }

    #[test]
    fn a_node_whose_key_never_came_is_cleaned_away() {
        let mut store = settings(PowerFlash::new(3, 1024, 4), murmur3);
        store.save("kept", b"1").unwrap();
        // As if the power went before the key was written: a value and a node, and nothing more.
        let hash = murmur3(b"lost") & HASH_MASK | 1 << 31;
        store.store.write(data_of_name(hash), b"orphan").unwrap();
        let last = store.last;
        store
            .write_node(
                ll_node(hash),
                Node {
                    previous: last,
                    next: 0,
                },
            )
            .unwrap();
        let before = Node {
            previous: store.second_to_last,
            next: ll_node(hash),
        };
        store.write_node(last, before).unwrap();
        let mut again = settings(store.into_store().release(), murmur3);
        assert_eq!(all(&mut again).keys().cloned().collect::<Vec<_>>(), ["kept"]);
        let mut zms = again.into_store();
        assert_eq!(zms.length(ll_node(hash)), Err(ZmsError::NotFound));
        assert_eq!(zms.length(data_of_name(hash)), Err(ZmsError::NotFound));
    }
}
