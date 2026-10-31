//! The decisions behind `hermes::mm`: which physical frames are free, which virtual pages are, and
//! what's been mapped where. Pure numbers; pages and frames here are indices, not addresses.

use crate::pagetable::Attr;

/// A set of numbered things, allocated singly or in runs.
pub struct Bitmap<const WORDS: usize> {
    /// A set bit is in use. Anything past `len` is always in use.
    used: [u32; WORDS],
    len: usize,
    free: usize,
    /// Where the last single allocation ended, so that what's freed isn't reused at once.
    cursor: usize,
}

impl<const WORDS: usize> Bitmap<WORDS> {
    pub const fn new() -> Self {
        Self {
            used: [0; WORDS],
            len: 0,
            free: 0,
            cursor: 0,
        }
    }

    /// Starts over with `len` things, all free.
    pub fn init(&mut self, len: usize) {
        assert!(len <= WORDS * 32, "more than this was built for");
        self.used = [0; WORDS];
        self.len = len;
        self.free = len;
        self.cursor = 0;
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub const fn free_count(&self) -> usize {
        self.free
    }

    pub fn is_used(&self, index: usize) -> bool {
        self.used[index / 32] >> (index % 32) & 1 != 0
    }

    fn mark(&mut self, index: usize, used: bool) {
        assert!(index < self.len, "out of range");
        assert_ne!(self.is_used(index), used, "already in that state");
        if used {
            self.used[index / 32] |= 1 << (index % 32);
            self.free -= 1;
        } else {
            self.used[index / 32] &= !(1 << (index % 32));
            self.free += 1;
        }
    }

    /// Takes any one.
    pub fn alloc(&mut self) -> Option<usize> {
        if self.free == 0 {
            return None;
        }
        for offset in 0..self.len {
            let index = (self.cursor + offset) % self.len;
            if !self.is_used(index) {
                self.mark(index, true);
                self.cursor = (index + 1) % self.len;
                return Some(index);
            }
        }
        unreachable!("the count says one is free");
    }

    /// Takes the first run of `count` in a row.
    pub fn alloc_run(&mut self, count: usize) -> Option<usize> {
        if count == 0 || count > self.free {
            return None;
        }
        let mut run = 0;
        for index in 0..self.len {
            run = if self.is_used(index) { 0 } else { run + 1 };
            if run == count {
                let start = index + 1 - count;
                for at in start..=index {
                    self.mark(at, true);
                }
                return Some(start);
            }
        }
        None
    }

    /// Gives one back. Giving back what's free is a bug, and panics.
    pub fn release(&mut self, index: usize) {
        self.mark(index, false);
    }

    pub fn release_run(&mut self, start: usize, count: usize) {
        for index in start..start + count {
            self.release(index);
        }
    }
}

impl<const WORDS: usize> Default for Bitmap<WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

/// The words a [`Bitmap`] of `bits` needs.
pub const fn bitmap_words(bits: usize) -> usize {
    bits.div_ceil(32)
}

/// What a mapping can be asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct MapFlags(pub u32);

impl MapFlags {
    /// Readable, as everything is, and nothing else. Writing to it faults.
    pub const READ: Self = Self(0);
    /// Writable as well.
    pub const RW: Self = Self(1 << 0);
    /// Executable, by the kernel, or by user mode if it's for user mode. Not with [`MapFlags::RW`].
    pub const X: Self = Self(1 << 1);
    /// Reachable by the threads of one domain, and the kernel working on their behalf.
    pub const USER: Self = Self(1 << 2);
    /// Doesn't have to be cleared first, as `K_MEM_MAP_UNINIT`. Not for user mode, whom it would show
    /// whatever was there.
    pub const UNINIT: Self = Self(1 << 3);
    /// Stays in memory, as `K_MEM_MAP_LOCK`. Without demand paging everything does.
    pub const LOCK: Self = Self(1 << 4);
    /// Memory-mapped device registers, for [`hermes::mm::map_phys`]: uncached. Kernel only.
    pub const DEVICE: Self = Self(1 << 5);

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// What the page tables should say, if this makes sense at all. Writable and executable at once
    /// is refused, on hardware that could enforce that or not.
    pub fn attr(self) -> Result<Attr, BadFlags> {
        let (rw, x, user, device) = (
            self.contains(Self::RW),
            self.contains(Self::X),
            self.contains(Self::USER),
            self.contains(Self::DEVICE),
        );
        if rw && x || device && (user || x) || user && self.contains(Self::UNINIT) {
            return Err(BadFlags);
        }
        Ok(match (user, rw, x, device) {
            (false, _, _, true) => Attr::KernelDevice,
            (false, true, _, _) => Attr::KernelData,
            (false, false, true, _) => Attr::KernelCode,
            (false, false, false, _) => Attr::KernelReadOnly,
            (true, true, _, _) => Attr::UserData,
            (true, false, true, _) => Attr::UserCode,
            (true, false, false, _) => Attr::UserReadOnly,
        })
    }
}

/// Flags that make no sense together.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BadFlags;

/// Whose a mapping is. In a domain's window only that domain's threads, and the kernel when it's
/// working for one of them, have the entries that map it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Space {
    Kernel,
    Domain(u16),
}

/// Something mapped. The pages either side of it, which are its guard, are held for it too, and
/// are never mapped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mapping {
    pub first_page: usize,
    pub pages: usize,
    pub space: Space,
    /// It has frames of its own, which go when it does, rather than addresses it was given.
    pub anon: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MappingError {
    /// Nothing's mapped exactly there.
    NotMapped,
    /// No room in the table.
    TableFull,
}

/// A fixed table of what's mapped.
pub struct Mappings<const N: usize> {
    entries: [Option<Mapping>; N],
}

impl<const N: usize> Mappings<N> {
    pub const fn new() -> Self {
        Self { entries: [None; N] }
    }

    pub fn add(&mut self, mapping: Mapping) -> Result<(), MappingError> {
        let slot = self
            .entries
            .iter_mut()
            .find(|e| e.is_none())
            .ok_or(MappingError::TableFull)?;
        *slot = Some(mapping);
        Ok(())
    }

    /// The mapping that starts at `first_page` and is `pages` long, exactly.
    pub fn exact(&self, first_page: usize, pages: usize) -> Result<Mapping, MappingError> {
        self.entries
            .iter()
            .flatten()
            .find(|m| m.first_page == first_page && m.pages == pages)
            .copied()
            .ok_or(MappingError::NotMapped)
    }

    /// The mapping with all of these pages in it.
    pub fn covering(&self, first_page: usize, pages: usize) -> Result<Mapping, MappingError> {
        self.entries
            .iter()
            .flatten()
            .find(|m| first_page >= m.first_page && first_page + pages <= m.first_page + m.pages)
            .copied()
            .ok_or(MappingError::NotMapped)
    }

    pub fn remove(&mut self, first_page: usize) {
        for entry in &mut self.entries {
            if entry.is_some_and(|m| m.first_page == first_page) {
                *entry = None;
            }
        }
    }

    /// Whether anything's mapped in this space.
    pub fn any_in(&self, space: Space) -> bool {
        self.entries.iter().flatten().any(|m| m.space == space)
    }
}

impl<const N: usize> Default for Mappings<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::vec::Vec;

    #[test]
    fn runs_never_overlap_and_all_comes_back() {
        let mut bitmap = Bitmap::<4>::new();
        bitmap.init(100);
        let mut state = 0x1234u64;
        let mut rand = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut live: Vec<(usize, usize)> = Vec::new();
        let mut used = BTreeSet::new();
        for _ in 0..4000 {
            if rand(2) == 0 {
                let count = 1 + rand(9) as usize;
                if let Some(start) = bitmap.alloc_run(count) {
                    for at in start..start + count {
                        assert!(used.insert(at), "{at} given out twice");
                    }
                    live.push((start, count));
                }
            } else if !live.is_empty() {
                let (start, count) = live.swap_remove(rand(live.len() as u64) as usize);
                bitmap.release_run(start, count);
                for at in start..start + count {
                    used.remove(&at);
                }
            }
            assert_eq!(bitmap.free_count(), 100 - used.len());
        }
        for (start, count) in live {
            bitmap.release_run(start, count);
        }
        assert_eq!(bitmap.free_count(), 100);
        assert_eq!(bitmap.alloc_run(100), Some(0));
        assert_eq!(bitmap.alloc_run(1), None);
    }

    #[test]
    fn single_allocation_gives_out_all_of_them_then_nothing() {
        let mut bitmap = Bitmap::<1>::new();
        bitmap.init(5);
        let got: BTreeSet<_> = (0..5).map(|_| bitmap.alloc().unwrap()).collect();
        assert_eq!(got.len(), 5);
        assert_eq!(bitmap.alloc(), None);
        bitmap.release(3);
        assert_eq!(bitmap.alloc(), Some(3));
    }

    #[test]
    #[should_panic(expected = "already in that state")]
    fn giving_back_what_is_free_is_refused() {
        let mut bitmap = Bitmap::<1>::new();
        bitmap.init(5);
        bitmap.release(2);
    }

    #[test]
    fn flags_become_what_page_tables_say() {
        use MapFlags as F;
        assert_eq!(F::RW.attr(), Ok(Attr::KernelData));
        assert_eq!(F::READ.attr(), Ok(Attr::KernelReadOnly));
        assert_eq!(F::X.attr(), Ok(Attr::KernelCode));
        assert_eq!(F::RW.union(F::USER).attr(), Ok(Attr::UserData));
        assert_eq!(F::USER.attr(), Ok(Attr::UserReadOnly));
        assert_eq!(F::X.union(F::USER).attr(), Ok(Attr::UserCode));
        assert_eq!(F::RW.union(F::DEVICE).attr(), Ok(Attr::KernelDevice));
        assert_eq!(F::DEVICE.attr(), Ok(Attr::KernelDevice));
        assert_eq!(F::RW.union(F::X).attr(), Err(BadFlags));
        assert_eq!(F::DEVICE.union(F::USER).attr(), Err(BadFlags));
        assert_eq!(F::UNINIT.union(F::USER).attr(), Err(BadFlags));
        assert_eq!(F::RW.union(F::UNINIT).attr(), Ok(Attr::KernelData));
    }

    #[test]
    fn mappings_are_found_exactly_or_by_what_they_cover() {
        let mut table = Mappings::<2>::new();
        let one = Mapping {
            first_page: 10,
            pages: 4,
            space: Space::Kernel,
            anon: true,
        };
        table.add(one).unwrap();
        table
            .add(Mapping {
                first_page: 20,
                pages: 1,
                space: Space::Domain(3),
                anon: true,
            })
            .unwrap();
        assert_eq!(
            table.add(one),
            Err(MappingError::TableFull)
        );
        assert_eq!(table.exact(10, 4), Ok(one));
        assert_eq!(table.exact(10, 3), Err(MappingError::NotMapped));
        assert_eq!(table.covering(11, 2), Ok(one));
        assert_eq!(table.covering(13, 2), Err(MappingError::NotMapped));
        assert!(table.any_in(Space::Domain(3)));
        assert!(!table.any_in(Space::Domain(2)));
        table.remove(10);
        assert_eq!(table.exact(10, 4), Err(MappingError::NotMapped));
    }
}
