//! Settings kept in an NVS store. Each is one NVS value holding its key and its value together, so
//! that saving one is one write, and it can't come apart if the power goes. NVS's numbers are handed
//! out as they're needed, and looked up by walking what's there, as nothing's kept in RAM.
//!
//! ```text
//! | key length (u8) | key | value |
//! ```

use super::{MAX_KEY, SettingsError, check_key};
use crate::storage::Flash;
use crate::storage::nvs::{Found, Id, Nvs, NvsError};

/// A setting's key and value together, as written, are this much longer than the value at most.
pub const RECORD_OVERHEAD: usize = 1 + MAX_KEY;

impl From<NvsError> for SettingsError {
    fn from(error: NvsError) -> Self {
        match error {
            NvsError::NotFound => Self::NotFound,
            NvsError::Corrupt => Self::Corrupt,
            NvsError::NoSpace => Self::NoSpace,
            NvsError::TooBig => Self::ValueTooLong,
            NvsError::BufferTooSmall(length) => Self::BufferTooSmall(length),
            NvsError::IdOutOfRange => Self::NoSpace,
            NvsError::Flash(_) | NvsError::NotFormatted | NvsError::BadGeometry => Self::Storage,
        }
    }
}

/// Splits a record up, as it came from flash, so it could be anything.
pub fn split_record(record: &[u8]) -> Option<(&str, &[u8])> {
    let (&length, rest) = record.split_first()?;
    let (key, value) = rest.split_at_checked(usize::from(length))?;
    let key = core::str::from_utf8(key).ok()?;
    check_key(key).ok()?;
    Some((key, value))
}

/// Settings on top of a store. `RECORD` is the largest key and value together that can be handled,
/// which goes on the stack, and how many settings there can be comes from the store's memory.
pub struct NvsSettings<F: Flash, M: AsMut<[u8]>, const RECORD: usize> {
    store: Nvs<F, M>,
    limit: usize,
}

impl<F: Flash, M: AsMut<[u8]> + AsRef<[u8]>, const RECORD: usize> NvsSettings<F, M, RECORD> {
    /// Mounts the store, and if there's nothing on it that makes sense, starts it. A partition given
    /// to settings is theirs. `memory` is a bit per setting there can be.
    pub fn new(flash: F, memory: M) -> Result<Self, SettingsError> {
        let limit = memory.as_ref().len() * 8;
        let mut store = Nvs::new(flash, memory)?;
        store.mount_or_format()?;
        Ok(Self { store, limit })
    }

    /// Gives the store back.
    pub fn into_store(self) -> Nvs<F, M> {
        self.store
    }

    fn visit<R>(
        &mut self,
        mut each: impl FnMut(&mut Nvs<F, M>, &Found, &str, &[u8]) -> Option<R>,
    ) -> Result<Option<R>, SettingsError> {
        let mut record = [0; RECORD];
        let mut cursor = self.store.live()?;
        while let Some(found) = self.store.next_live(&mut cursor)? {
            // Too long means it's not one of these. Not knowing what it says, it's left alone.
            let Ok(length) = self.store.read_found(&found, &mut record) else {
                continue;
            };
            if let Some((key, value)) = split_record(&record[..length])
                && let Some(result) = each(&mut self.store, &found, key, value)
            {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    /// The number a key's kept under now.
    fn find_id(&mut self, wanted: &str) -> Result<Option<Id>, SettingsError> {
        self.visit(|_, found, key, _| (key == wanted).then_some(found.id))
    }

    /// The lowest number nothing's using. A number in use by something that won't read has to be
    /// avoided too, so this goes by the store's walk rather than what parses. If the log's damaged
    /// that's as much as can be known of a number, and what's unreachable is on its way out anyway.
    fn free_id(&mut self) -> Result<Id, SettingsError> {
        for candidate in 0..self.limit.min(usize::from(Id::MAX) + 1) {
            let id = candidate as Id;
            match self.store.length(id) {
                Err(NvsError::NotFound | NvsError::Corrupt) => return Ok(id),
                Ok(_) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(SettingsError::NoSpace)
    }

    /// Saves a setting, replacing what was there. Once this returns it's kept, and if the power goes
    /// first, either the old or the new one will be found, and nothing in between.
    pub fn save(&mut self, key: &str, value: &[u8]) -> Result<(), SettingsError> {
        check_key(key)?;
        let total = 1 + key.len() + value.len();
        if total > RECORD {
            return Err(SettingsError::ValueTooLong);
        }
        // Damage has to be no reason not to save, as saving is what moves the log along, and what's
        // damaged is only dropped when that gets there.
        let id = match self.find_id(key) {
            Ok(Some(id)) => id,
            Ok(None) | Err(SettingsError::Corrupt) => self.free_id()?,
            Err(error) => return Err(error),
        };
        let mut record = [0; RECORD];
        record[0] = key.len() as u8;
        record[1..1 + key.len()].copy_from_slice(key.as_bytes());
        record[1 + key.len()..total].copy_from_slice(value);
        self.store.write(id, &record[..total])?;
        Ok(())
    }

    /// Removes a setting. Not there to start with is fine.
    pub fn delete(&mut self, key: &str) -> Result<(), SettingsError> {
        check_key(key)?;
        if let Some(id) = self.find_id(key)? {
            self.store.delete(id)?;
        }
        Ok(())
    }

    /// Reads a setting's value, and returns how long it is.
    pub fn read(&mut self, wanted: &str, buffer: &mut [u8]) -> Result<usize, SettingsError> {
        check_key(wanted)?;
        let found = self.visit(|_, _, key, value| {
            (key == wanted).then(|| match buffer.get_mut(..value.len()) {
                Some(out) => {
                    out.copy_from_slice(value);
                    Ok(value.len())
                }
                None => Err(SettingsError::BufferTooSmall(value.len())),
            })
        })?;
        found.ok_or(SettingsError::NotFound)?
    }

    /// Goes through every setting, in no particular order. If the store's damaged, whatever could be
    /// found goes by first, and then comes the error.
    pub fn for_each(&mut self, mut visit: impl FnMut(&str, &[u8])) -> Result<(), SettingsError> {
        self.visit(|_, _, key, value| {
            visit(key, value);
            None::<()>
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sim::SimFlash;
    use crate::storage::{FlashGeometry, StorageError};
    use crate::testutil::Rng;
    use std::collections::BTreeMap;
    use std::string::{String, ToString};
    use std::vec;
    use std::vec::Vec;

    type Flash4 = SimFlash<Vec<u8>>;
    type Settings = NvsSettings<Flash4, [u8; 4], 128>;

    fn settings() -> Settings {
        NvsSettings::new(SimFlash::new(vec![0; 4 * 512], 512, 4), [0; 4]).unwrap()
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

    #[test]
    fn saving_and_reading_and_deleting() {
        let mut store = settings();
        let mut buffer = [0; 32];
        assert_eq!(store.read("net/ip", &mut buffer), Err(SettingsError::NotFound));
        store.save("net/ip", b"10.0.0.1").unwrap();
        store.save("net/mask", b"").unwrap();
        assert_eq!(store.read("net/ip", &mut buffer), Ok(8));
        assert_eq!(&buffer[..8], b"10.0.0.1");
        assert_eq!(store.read("net/mask", &mut buffer), Ok(0));
        store.save("net/ip", b"10.0.0.2").unwrap();
        assert_eq!(store.read("net/ip", &mut buffer), Ok(8));
        assert_eq!(&buffer[..8], b"10.0.0.2");
        assert_eq!(store.read("net/ip", &mut [0; 2]), Err(SettingsError::BufferTooSmall(8)));
        store.delete("net/ip").unwrap();
        store.delete("net/ip").unwrap();
        assert_eq!(store.read("net/ip", &mut buffer), Err(SettingsError::NotFound));
        assert_eq!(all(&mut store).len(), 1);
    }

    #[test]
    fn what_isnt_a_key_or_doesnt_fit_is_refused() {
        let mut store = settings();
        assert_eq!(store.save("a//b", b"x"), Err(SettingsError::BadKey));
        assert_eq!(store.read("", &mut [0; 1]), Err(SettingsError::BadKey));
        assert_eq!(store.delete("/a"), Err(SettingsError::BadKey));
        assert_eq!(store.save("a", &[0; 200]), Err(SettingsError::ValueTooLong));
    }

    #[test]
    fn too_many_settings_is_no_space_and_a_number_gets_reused() {
        let mut store: NvsSettings<_, [u8; 1], 64> =
            NvsSettings::new(SimFlash::new(vec![0; 4 * 512], 512, 4), [0; 1]).unwrap();
        for index in 0..8 {
            store.save(&std::format!("k{}", index), b"v").unwrap();
        }
        assert_eq!(store.save("k8", b"v"), Err(SettingsError::NoSpace));
        store.delete("k3").unwrap();
        store.save("k8", b"v").unwrap();
        store.save("k0", b"changed, not added").unwrap();
    }

    #[test]
    fn records_from_flash_are_taken_apart_with_suspicion() {
        assert_eq!(split_record(b"\x01ab"), Some(("a", &b"b"[..])));
        assert_eq!(split_record(b"\x01a"), Some(("a", &b""[..])));
        for bad in [
            &b""[..],
            b"\x00",
            b"\x05ab",
            b"\xff",
            b"\x02\xff\xfe",
            b"\x01/",
            b"\x03a//",
        ] {
            assert_eq!(split_record(bad), None, "{:?}", bad);
        }
    }

    #[test]
    fn random_operations_match_a_model_across_remounts() {
        let keys: Vec<String> = (0..12).map(|i| std::format!("sub{}/key{}", i % 3, i)).collect();
        for seed in 1..=50 {
            let mut rng = Rng::new(seed);
            let mut store = settings();
            let mut model = BTreeMap::new();
            for step in 0..600 {
                let key = &keys[rng.below(12) as usize];
                match rng.below(8) {
                    0..=4 => {
                        let value: Vec<u8> = (0..rng.below(40)).map(|_| rng.next() as u8).collect();
                        match store.save(key, &value) {
                            Ok(()) => {
                                model.insert(key.clone(), value);
                            }
                            Err(SettingsError::NoSpace) => {}
                            Err(error) => panic!("{:?}", error),
                        }
                    }
                    5 => match store.delete(key) {
                        Ok(()) => {
                            model.remove(key);
                        }
                        Err(SettingsError::NoSpace) => {}
                        Err(error) => panic!("{:?}", error),
                    },
                    6 => {
                        let (flash, memory) = store.into_store().release();
                        store = NvsSettings::new(flash, memory).unwrap();
                    }
                    _ => assert_eq!(all(&mut store), model, "seed {} step {}", seed, step),
                }
            }
        }
    }

    #[test]
    fn damage_doesnt_stop_settings_being_saved_and_passes_in_time() {
        let mut store = settings();
        store.save("old/one", b"kept long ago").unwrap();
        store.save("old/two", b"also").unwrap();
        // The slot of the first, which is the one furthest up the first sector, zeroed as rot might.
        let (mut flash, memory) = store.into_store().release();
        flash.write(512 - 20, &[0; 20]).unwrap();
        let mut store: Settings = NvsSettings::new(flash, memory).unwrap();
        assert_eq!(store.for_each(|_, _| {}), Err(SettingsError::Corrupt));
        store.save("new/one", b"saved after").unwrap();
        let mut buffer = [0; 32];
        assert_eq!(store.read("new/one", &mut buffer), Ok(11));
        assert_eq!(store.read("old/two", &mut buffer), Ok(4), "newer than the damage");
        // Round the ring, and then what's left is all that's left.
        for round in 0..100u8 {
            store.save("new/one", &[round; 30]).unwrap();
        }
        assert_eq!(store.for_each(|_, _| {}), Ok(()));
        assert_eq!(store.read("new/one", &mut buffer), Ok(30));
        assert_eq!(store.read("old/two", &mut buffer), Ok(4));
    }

    /// Flash whose power goes at a given operation, with the operation half done.
    struct Failing {
        flash: Flash4,
        budget: usize,
        dead: bool,
    }

    impl Flash for Failing {
        fn geometry(&self) -> FlashGeometry {
            self.flash.geometry()
        }

        fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
            if self.dead {
                return Err(StorageError::Device);
            }
            self.flash.read(offset, buffer)
        }

        fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
            if self.dead {
                return Err(StorageError::Device);
            }
            if self.budget == 0 {
                self.dead = true;
                let half = (data.len() / 2) & !3;
                self.flash.write(offset, &data[..half])?;
                return Err(StorageError::Device);
            }
            self.budget -= 1;
            self.flash.write(offset, data)
        }

        fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
            if self.dead {
                return Err(StorageError::Device);
            }
            if self.budget == 0 {
                self.dead = true;
                return Err(StorageError::Device);
            }
            self.budget -= 1;
            self.flash.erase(offset, length)
        }
    }

    /// NVS has its own test of this, in much greater depth. This is that a setting, a key and a value
    /// together, comes through whole, with the lookup that goes with it, at every point.
    #[test]
    fn losing_power_at_every_operation_leaves_each_setting_old_or_new() {
        let script: Vec<(String, Vec<u8>)> = (0..80)
            .map(|i: usize| (std::format!("a/k{}", i % 5), vec![i as u8; 10 + i % 30]))
            .collect();
        let mut budget = 0;
        let mut cuts = 0;
        loop {
            let flash = Failing {
                flash: SimFlash::new(vec![0; 3 * 512], 512, 4),
                budget,
                dead: false,
            };
            let mut promised: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            let mut in_flight = None;
            let mut finished = true;
            match NvsSettings::<_, [u8; 4], 128>::new(flash, [0; 4]) {
                Err(_) => finished = false,
                Ok(mut store) => {
                    for (key, value) in &script {
                        in_flight = Some((key.clone(), value.clone()));
                        if store.save(key, value).is_err() {
                            finished = false;
                            break;
                        }
                        promised.insert(key.clone(), value.clone());
                        in_flight = None;
                    }
                    if finished {
                        assert!(budget > 100, "only {} operations", budget);
                        std::println!("settings power loss coverage: {} operations cut in turn", cuts);
                        return;
                    }
                    let (flash, memory) = store.into_store().release();
                    let mut flash = flash;
                    flash.dead = false;
                    flash.budget = usize::MAX;
                    let mut after = NvsSettings::<_, [u8; 4], 128>::new(flash, memory).unwrap();
                    let mut found = BTreeMap::new();
                    after
                        .for_each(|key, value| {
                            assert!(found.insert(key.to_string(), value.to_vec()).is_none());
                        })
                        .unwrap();
                    if let Some((key, value)) = in_flight {
                        let actual = found.get(&key);
                        assert!(
                            actual == promised.get(&key) || actual == Some(&value),
                            "budget {}",
                            budget
                        );
                        match actual {
                            Some(actual) => promised.insert(key, actual.clone()),
                            None => promised.remove(&key),
                        };
                    }
                    assert_eq!(found, promised, "budget {}", budget);
                }
            }
            assert!(!finished);
            cuts += 1;
            budget += 1;
        }
    }
}
