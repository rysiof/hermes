//! A hash table of fixed capacity, after Zephyr's `lib/hash` maps, as open addressing with linear probing,
//! like its `oa_lp`, but with entries moved back on removal, so nothing is ever left as a tombstone and a
//! lookup doesn't slow down with the churn. It takes all of its memory up front and never allocates.
//! A table near full is slow, as probes get long, so give it some spare room.

use crate::hash::Fnv1a;
use core::hash::{Hash, Hasher};

#[derive(Debug)]
pub struct HashMap<K, V, const N: usize> {
    slots: [Option<(K, V)>; N],
    len: usize,
}

impl<K: Hash + Eq, V, const N: usize> HashMap<K, V, N> {
    pub const fn new() -> Self {
        Self {
            slots: [const { None }; N],
            len: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub const fn capacity(&self) -> usize {
        N
    }

    fn home(key: &K) -> usize {
        let mut hasher = Fnv1a::default();
        key.hash(&mut hasher);
        hasher.finish() as usize % N
    }

    /// Where a key is, or the empty slot where it would go, or nothing if it's full without it.
    fn find(&self, key: &K) -> Option<usize> {
        if N == 0 {
            return None;
        }
        let mut at = Self::home(key);
        for _ in 0..N {
            match &self.slots[at] {
                Some((other, _)) if other != key => at = (at + 1) % N,
                _ => return Some(at),
            }
        }
        None
    }

    /// Sets a key's value, returning what it had. When there's no room, the pair comes back.
    pub fn insert(&mut self, key: K, value: V) -> Result<Option<V>, (K, V)> {
        let Some(at) = self.find(&key) else {
            return Err((key, value));
        };
        let old = self.slots[at].replace((key, value));
        if old.is_none() {
            self.len += 1;
        }
        Ok(old.map(|(_, value)| value))
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        self.slots[self.find(key)?].as_ref().map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let at = self.find(key)?;
        self.slots[at].as_mut().map(|(_, value)| value)
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.get(key).is_some()
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let mut hole = self.find(key)?;
        let (_, value) = self.slots[hole].take()?;
        self.len -= 1;
        // Whatever comes after, in the run of slots in use, might have had to go past this one to get
        // where it is. Moving those back means a search that stops at an empty slot still finds them.
        let mut at = hole;
        for _ in 1..N {
            at = (at + 1) % N;
            let Some((next, _)) = &self.slots[at] else {
                break;
            };
            let home = Self::home(next);
            let distance_to_home = (at + N - home) % N;
            let distance_to_hole = (at + N - hole) % N;
            if distance_to_home >= distance_to_hole {
                self.slots[hole] = self.slots[at].take();
                hole = at;
            }
        }
        Some(value)
    }

    pub fn clear(&mut self) {
        self.slots.iter_mut().for_each(|slot| *slot = None);
        self.len = 0;
    }

    /// Every pair, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.slots
            .iter()
            .filter_map(|slot| slot.as_ref().map(|(key, value)| (key, value)))
    }
}

impl<K: Hash + Eq, V, const N: usize> Default for HashMap<K, V, N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::HashMap as Model;

    #[test]
    fn full_gives_it_back_and_a_replacement_still_works() {
        let mut map = HashMap::<u32, u32, 2>::new();
        assert_eq!(map.insert(1, 10), Ok(None));
        assert_eq!(map.insert(2, 20), Ok(None));
        assert_eq!(map.insert(3, 30), Err((3, 30)));
        assert_eq!(map.insert(1, 11), Ok(Some(10)));
        assert_eq!(map.get(&3), None);
        assert_eq!(map.remove(&3), None);
        assert_eq!(map.remove(&1), Some(11));
        assert_eq!(map.insert(3, 30), Ok(None));
    }

    #[test]
    fn no_capacity_at_all() {
        let mut map = HashMap::<u32, u32, 0>::new();
        assert_eq!(map.insert(1, 1), Err((1, 1)));
        assert_eq!(map.get(&1), None);
        assert_eq!(map.remove(&1), None);
    }

    #[test]
    fn strings_as_keys() {
        let mut map = HashMap::<&str, u8, 4>::new();
        map.insert("one", 1).unwrap();
        map.insert("two", 2).unwrap();
        assert_eq!(map.get(&"two"), Some(&2));
        *map.get_mut(&"one").unwrap() = 9;
        assert_eq!(map.get(&"one"), Some(&9));
        map.clear();
        assert!(map.is_empty());
        assert_eq!(map.get(&"one"), None);
    }

    fn churn<const N: usize>(seed: u64, keys: u64) {
        let mut rng = Rng::new(seed);
        let mut map = HashMap::<u64, u64, N>::new();
        let mut model = Model::new();
        for _ in 0..4000 {
            let key = rng.below(keys);
            match rng.below(3) {
                0 => {
                    let value = rng.next();
                    let full = model.len() == N && !model.contains_key(&key);
                    match map.insert(key, value) {
                        Ok(old) => {
                            assert!(!full);
                            assert_eq!(old, model.insert(key, value));
                        }
                        Err(_) => assert!(full),
                    }
                }
                1 => assert_eq!(map.remove(&key), model.remove(&key)),
                _ => assert_eq!(map.get(&key), model.get(&key)),
            }
            assert_eq!(map.len(), model.len());
        }
        // Everything still findable, however it's been moved about.
        for (key, value) in &model {
            assert_eq!(map.get(key), Some(value));
        }
        assert_eq!(map.iter().count(), model.len());
        for (key, value) in map.iter() {
            assert_eq!(model.get(key), Some(value));
        }
    }

    #[test]
    fn against_a_model_at_every_fullness() {
        for seed in 0..30 {
            churn::<1>(seed, 3);
            churn::<7>(seed, 6);
            churn::<7>(seed, 40);
            churn::<64>(seed, 64);
            churn::<64>(seed, 1000);
        }
    }
}
