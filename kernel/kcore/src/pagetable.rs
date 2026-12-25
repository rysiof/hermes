//! Multi-level page tables, built from a fixed pool in safe code.
//!
//! Tables are identity mapped and live in a pool, so the only pointers here are entries,
//! and they're just numbers: a table's address gives its index in the pool. Each table
//! has an owner, which is what lets a domain's map start as a copy of the kernel's, sharing
//! whatever it doesn't change. A table is copied the first time an owner has to change it.
//!
//! The architecture only supplies an encoding, through [`Format`], so the walking and
//! splitting can be tested on the host against a model.
//!
//! All of that builds maps once, to replace them whole. A *window* is the other way of using them,
//! for what `hermes::mm` maps at runtime: a range of addresses away from the identity map, whose
//! root entries all point at tables made for it, kept in a root of their own that's never given to
//! the hardware. Any number of real roots can then share those entries, and so there's one entry per
//! page however many maps show it, which is where the hardware leaves its accessed and dirty bits.
//! See [`PageTables::write_page`].

/// Entries per table, on every format so far.
pub const ENTRIES: usize = 512;
pub const PAGE_SIZE: usize = 4096;

/// One page table.
#[derive(Clone, Copy)]
#[repr(C, align(4096))]
pub struct Table(pub [u64; ENTRIES]);

impl Table {
    pub const fn empty() -> Self {
        Self([0; ENTRIES])
    }
}

/// What a mapping allows. "User" variants are for user mode and the kernel alike.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Attr {
    KernelCode,
    KernelReadOnly,
    KernelData,
    KernelDevice,
    /// Read and execute for both, because the kernel's own code runs through this in images
    /// that show their code to user mode.
    UserCode,
    UserReadOnly,
    UserData,
}

/// How one architecture encodes its entries.
pub trait Format {
    /// How many levels a walk takes, root included.
    const LEVELS: usize;
    /// The highest level (nearest the root) at which a mapping may be a block.
    const FIRST_BLOCK_LEVEL: usize;
    /// Entries per table. The same at every level, in every format that has this shape.
    const ENTRIES: usize = ENTRIES;

    /// log2 of how much memory one entry at `level` covers.
    fn shift(level: usize) -> u32 {
        shift_of(Self::LEVELS, level)
    }
    /// Reads an entry out of a table, whatever size entries are.
    fn get(table: &Table, index: usize) -> u64 {
        table.0[index]
    }
    fn set(table: &mut Table, index: usize, entry: u64) {
        table.0[index] = entry;
    }
    /// How many bytes an entry takes in a table.
    fn entry_size() -> usize {
        size_of::<u64>()
    }
    /// Makes a table one of entries that all read back as zero, as a new table is: memory of zeros,
    /// unless zero means something to the hardware, as an Xtensa entry of zeros maps page 0 for the
    /// kernel to read. In place, as a table on the stack would be a page of it.
    fn clear_table(table: &mut Table) {
        table.0.fill(0);
    }

    fn table_entry(phys: u64) -> u64;
    /// An entry at `level` linking to the table at `phys`. The same at every level, unless a format's
    /// root differs: PAE's four root entries have no permissions in them at all.
    fn table_entry_at(phys: u64, _level: usize) -> u64 {
        Self::table_entry(phys)
    }
    fn leaf_entry(phys: u64, level: usize, attr: Attr) -> u64;
    fn is_table(entry: u64, level: usize) -> bool;
    fn is_present(entry: u64) -> bool;
    fn table_phys(entry: u64) -> u64;
    /// What the `index`-th entry of a table replacing the block `entry` must be.
    fn split_entry(entry: u64, level: usize, index: usize) -> u64;
    /// Where a leaf entry maps to, and with what.
    fn decode_leaf(entry: u64, level: usize) -> (u64, Attr);

    /// A last-level entry for a window, which says if the page has been used and written since it was
    /// last asked. Those it hasn't must fault on the access that would change that, unless the hardware
    /// will note it by itself in the entry. It's never zero, which is what nothing mapped looks like.
    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64;
    /// What a [`Format::page_entry`] now says, including what the hardware has noted since.
    fn page_track(entry: u64) -> Track;
    /// Where a [`Format::page_entry`] maps to.
    fn page_phys(entry: u64) -> u64;
}

/// Whether a page has been used, and written, as far as the hardware's entry for it knows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Track {
    pub accessed: bool,
    pub dirty: bool,
}

impl Track {
    /// As for a page in use, for which nothing's left to find out.
    pub const USED: Self = Self {
        accessed: true,
        dirty: true,
    };
}

/// What a write to tables has to tell the hardware: `len` bytes at `phys` were written. A driver's
/// chance to make them visible to the walker before the next write, which may link to them.
pub trait TableSink {
    fn written(&mut self, phys: u64, len: usize);
    /// Puts `new` in place of a page's entry, the `len` bytes at `entry`, and returns what was there, in
    /// one step that nothing can get between: with several CPUs, another's MMU can be setting the
    /// accessed and dirty bits of an entry while this one takes it away, and what's read first and then
    /// written over would miss a bit set in between, and with it a page's last write. `None` leaves it
    /// to the caller's read and write, which is all it takes where nothing else writes entries. Only for
    /// formats that keep an entry in memory just as it's given here. `entry` is the pool's own pointer
    /// to it, made from the one reference there is to the tables, and aligned for an entry.
    fn exchange(&mut self, _entry: *mut u8, _len: usize, _new: u64) -> Option<u64> {
        None
    }
    /// As `exchange`, but only if the entry still says `old`: `Err` with what it says instead, having
    /// changed nothing, if an MMU got there first. This is how an entry changes while it's in use on
    /// another CPU, without ever saying anything but what it did or what it's to say.
    fn compare_exchange(&mut self, _entry: *mut u8, _len: usize, _old: u64, _new: u64) -> Option<Result<(), u64>> {
        None
    }
}

impl<F: FnMut(u64, usize)> TableSink for F {
    fn written(&mut self, phys: u64, len: usize) {
        self(phys, len);
    }
}

/// What happened in a [`PageTables::write_page`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PageWrite {
    /// The entry it replaced.
    pub old: u64,
    /// A table below the window's own became empty, and went back to the pool. Any walk through it
    /// that the hardware has cached has to go before it's used for something else.
    pub freed_table: bool,
}

/// log2 of how much memory one entry at `level` covers.
pub const fn shift_of(levels: usize, level: usize) -> u32 {
    12 + 9 * (levels - 1 - level) as u32
}

/// Marks a pool table nobody owns.
pub const FREE: u16 = 0;

/// Why a mapping couldn't be built.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OutOfTables;

/// What building maps needs of a set of tables, whatever shape they are. A table is known by its
/// number in the set, and each has an owner: see the methods of [`Pool`] for what these do.
pub trait PageTables {
    fn new_root(&mut self, owner: u16) -> Result<usize, OutOfTables>;
    fn clone_root(&mut self, from: usize, owner: u16) -> Result<usize, OutOfTables>;
    fn free_owner(&mut self, owner: u16);
    fn rename_owner(&mut self, from: u16, to: u16);
    fn map(&mut self, root: usize, owner: u16, start: usize, size: usize, attr: Attr) -> Result<(), OutOfTables>;

    /// How much memory a root entry covers, which is what a window is made of.
    fn root_entry_size() -> usize;
    /// Makes the tables just below `root` for all of `start..start + size`, so that a copy of
    /// its entries sees everything that ever happens in the window. They last as long as `owner`.
    fn prepare_window(
        &mut self,
        root: usize,
        owner: u16,
        start: usize,
        size: usize,
        sink: &mut impl TableSink,
    ) -> Result<(), OutOfTables>;
    /// Makes `to` show the window in `from`, by copying the root entries.
    fn share_window(&mut self, from: usize, to: usize, start: usize, size: usize, sink: &mut impl TableSink);
    /// The entry for a page of a window, zero if there's nothing there.
    fn read_page(&self, root: usize, addr: usize) -> u64;
    /// Replaces the entry for a page of a window, making the tables that takes. Writing zero takes away
    /// any tables that leaves empty, but not those from `prepare_window`. What's written is told to
    /// `sink` as it goes, so a new table is seen before what links to it.
    fn write_page(
        &mut self,
        root: usize,
        owner: u16,
        addr: usize,
        entry: u64,
        sink: &mut impl TableSink,
    ) -> Result<PageWrite, OutOfTables>;
    /// Changes the entry for a page of a window that has one, to what `change` makes of what it says,
    /// and returns what it said in its last moment, or zero, having done nothing, if nothing's there.
    /// The entry goes from the one to the other with nothing in between, and in particular is never
    /// nothing: a CPU walking the tables meanwhile finds the page, one way or the other. Where MMUs
    /// write to entries, `change` is asked again for each time one got in first.
    fn change_page(
        &mut self,
        root: usize,
        addr: usize,
        change: &mut dyn FnMut(u64) -> u64,
        sink: &mut impl TableSink,
    ) -> u64;
    /// What `write_page` would have wanted to give the hardware: for `Format`s these are its.
    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64;
    fn page_track(entry: u64) -> Track;
    fn page_phys(entry: u64) -> u64;
}

impl<F: Format> PageTables for Pool<'_, F> {
    fn new_root(&mut self, owner: u16) -> Result<usize, OutOfTables> {
        Pool::new_root(self, owner)
    }
    fn clone_root(&mut self, from: usize, owner: u16) -> Result<usize, OutOfTables> {
        Pool::clone_root(self, from, owner)
    }
    fn free_owner(&mut self, owner: u16) {
        Pool::free_owner(self, owner);
    }
    fn rename_owner(&mut self, from: u16, to: u16) {
        Pool::rename_owner(self, from, to);
    }
    fn map(&mut self, root: usize, owner: u16, start: usize, size: usize, attr: Attr) -> Result<(), OutOfTables> {
        Pool::map(self, root, owner, start, size, attr)
    }
    fn root_entry_size() -> usize {
        1usize << F::shift(0)
    }
    fn prepare_window(
        &mut self,
        root: usize,
        owner: u16,
        start: usize,
        size: usize,
        sink: &mut impl TableSink,
    ) -> Result<(), OutOfTables> {
        let shift = F::shift(0);
        for index in (start >> shift)..((start + size - 1) >> shift) + 1 {
            self.ensure_below_root(root, owner, index, sink)?;
        }
        Ok(())
    }
    fn share_window(&mut self, from: usize, to: usize, start: usize, size: usize, sink: &mut impl TableSink) {
        let shift = F::shift(0);
        for index in (start >> shift)..((start + size - 1) >> shift) + 1 {
            let entry = F::get(&self.tables[from], index);
            F::set(&mut self.tables[to], index, entry);
            sink.written(self.entry_phys(to, index), F::entry_size());
        }
    }
    fn read_page(&self, root: usize, addr: usize) -> u64 {
        Pool::read_page(self, root, addr)
    }
    fn write_page(
        &mut self,
        root: usize,
        owner: u16,
        addr: usize,
        entry: u64,
        sink: &mut impl TableSink,
    ) -> Result<PageWrite, OutOfTables> {
        Pool::write_page(self, root, owner, addr, entry, sink)
    }
    fn change_page(
        &mut self,
        root: usize,
        addr: usize,
        change: &mut dyn FnMut(u64) -> u64,
        sink: &mut impl TableSink,
    ) -> u64 {
        Pool::change_page(self, root, addr, change, sink)
    }
    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64 {
        F::page_entry(phys, attr, track)
    }
    fn page_track(entry: u64) -> Track {
        F::page_track(entry)
    }
    fn page_phys(entry: u64) -> u64 {
        F::page_phys(entry)
    }
}

/// A pool of tables, at `base` in the address space, with one owner per table.
pub struct Pool<'a, F: Format> {
    tables: &'a mut [Table],
    owners: &'a mut [u16],
    base: u64,
    _format: core::marker::PhantomData<F>,
}

impl<'a, F: Format> Pool<'a, F> {
    pub fn new(tables: &'a mut [Table], owners: &'a mut [u16], base: u64) -> Self {
        assert_eq!(tables.len(), owners.len());
        Self {
            tables,
            owners,
            base,
            _format: core::marker::PhantomData,
        }
    }

    /// The address to hand the hardware for a root.
    pub fn phys(&self, table: usize) -> u64 {
        self.base + (table * PAGE_SIZE) as u64
    }

    fn index_of(&self, phys: u64) -> usize {
        ((phys - self.base) / PAGE_SIZE as u64) as usize
    }

    fn allocate(&mut self, owner: u16) -> Result<usize, OutOfTables> {
        let index = self.owners.iter().position(|o| *o == FREE).ok_or(OutOfTables)?;
        self.owners[index] = owner;
        F::clear_table(&mut self.tables[index]);
        Ok(index)
    }

    /// Makes an empty root.
    pub fn new_root(&mut self, owner: u16) -> Result<usize, OutOfTables> {
        self.allocate(owner)
    }

    /// Makes a root that starts out sharing everything with `from`.
    pub fn clone_root(&mut self, from: usize, owner: u16) -> Result<usize, OutOfTables> {
        let root = self.allocate(owner)?;
        self.tables[root] = self.tables[from];
        Ok(root)
    }

    /// Gives all of one owner's tables back.
    pub fn free_owner(&mut self, owner: u16) {
        for slot in self.owners.iter_mut().filter(|o| **o == owner) {
            *slot = FREE;
        }
    }

    /// Hands all of one owner's tables to another.
    pub fn rename_owner(&mut self, from: u16, to: u16) {
        for slot in self.owners.iter_mut().filter(|o| **o == from) {
            *slot = to;
        }
    }

    /// How many tables are unused.
    pub fn free_count(&self) -> usize {
        self.owners.iter().filter(|o| **o == FREE).count()
    }

    /// Maps `start..start + size` to itself. Both must be multiples of a page. A partial
    /// failure leaves the owner's map half changed, so callers build on a spare owner.
    pub fn map(&mut self, root: usize, owner: u16, start: usize, size: usize, attr: Attr) -> Result<(), OutOfTables> {
        let mut at = start as u64;
        let end = at + size as u64;
        while at < end {
            at += self.map_one(root, owner, at, end, attr)?;
        }
        Ok(())
    }

    /// Writes the biggest leaf that fits at `at`, returning how much it covers.
    fn map_one(&mut self, root: usize, owner: u16, at: u64, end: u64, attr: Attr) -> Result<u64, OutOfTables> {
        let mut table = root;
        for level in 0..F::LEVELS {
            let shift = F::shift(level);
            let size = 1u64 << shift;
            let index = (at >> shift) as usize & (F::ENTRIES - 1);
            if level >= F::FIRST_BLOCK_LEVEL && at.is_multiple_of(size) && end - at >= size {
                F::set(&mut self.tables[table], index, F::leaf_entry(at, level, attr));
                return Ok(size);
            }
            table = self.descend(table, owner, index, level)?;
        }
        unreachable!("the last level's leaf always fits a page-aligned request");
    }

    /// The table below an entry, made private to `owner` and created or split as needed.
    fn descend(&mut self, table: usize, owner: u16, index: usize, level: usize) -> Result<usize, OutOfTables> {
        let entry = F::get(&self.tables[table], index);
        let child = if F::is_table(entry, level) {
            let child = self.index_of(F::table_phys(entry));
            if self.owners[child] == owner {
                return Ok(child);
            }
            let copy = self.allocate(owner)?;
            self.tables[copy] = self.tables[child];
            copy
        } else {
            let fresh = self.allocate(owner)?;
            if F::is_present(entry) {
                for slot in 0..F::ENTRIES {
                    F::set(&mut self.tables[fresh], slot, F::split_entry(entry, level, slot));
                }
            }
            fresh
        };
        let link = F::table_entry_at(self.phys(child), level);
        F::set(&mut self.tables[table], index, link);
        Ok(child)
    }

    fn entry_phys(&self, table: usize, index: usize) -> u64 {
        self.phys(table) + (index * F::entry_size()) as u64
    }

    fn index_at(addr: usize, level: usize) -> usize {
        (addr as u64 >> F::shift(level)) as usize & (F::ENTRIES - 1)
    }

    /// A new, empty table, seen by the hardware as that before anything links to it: it could have
    /// been anything before, including a table a walk could still follow.
    fn fresh_table(&mut self, owner: u16, sink: &mut impl TableSink) -> Result<usize, OutOfTables> {
        let table = self.allocate(owner)?;
        sink.written(self.phys(table), PAGE_SIZE);
        Ok(table)
    }

    fn ensure_below_root(
        &mut self,
        root: usize,
        owner: u16,
        index: usize,
        sink: &mut impl TableSink,
    ) -> Result<usize, OutOfTables> {
        let entry = F::get(&self.tables[root], index);
        if F::is_table(entry, 0) {
            return Ok(self.index_of(F::table_phys(entry)));
        }
        assert!(!F::is_present(entry), "a window can't overlap a block");
        let child = self.fresh_table(owner, sink)?;
        let link = F::table_entry_at(self.phys(child), 0);
        F::set(&mut self.tables[root], index, link);
        sink.written(self.entry_phys(root, index), F::entry_size());
        Ok(child)
    }

    /// The entry for a page of a window, zero if there's nothing there.
    pub fn read_page(&self, root: usize, addr: usize) -> u64 {
        let mut table = root;
        for level in 0..F::LEVELS - 1 {
            let entry = F::get(&self.tables[table], Self::index_at(addr, level));
            if !F::is_table(entry, level) {
                return 0;
            }
            table = self.index_of(F::table_phys(entry));
        }
        F::get(&self.tables[table], Self::index_at(addr, F::LEVELS - 1))
    }

    /// See [`PageTables::write_page`].
    pub fn write_page(
        &mut self,
        root: usize,
        owner: u16,
        addr: usize,
        entry: u64,
        sink: &mut impl TableSink,
    ) -> Result<PageWrite, OutOfTables> {
        // The tables on the way down, level by level, kept for the way back up.
        let mut path = [0usize; 8];
        path[0] = root;
        for level in 0..F::LEVELS - 1 {
            let table = path[level];
            let index = Self::index_at(addr, level);
            let walk = F::get(&self.tables[table], index);
            path[level + 1] = if F::is_table(walk, level) {
                self.index_of(F::table_phys(walk))
            } else if entry == 0 {
                return Ok(PageWrite {
                    old: 0,
                    freed_table: false,
                });
            } else {
                assert!(!F::is_present(walk), "a window can't overlap a block");
                let child = self.fresh_table(owner, sink)?;
                let link = F::table_entry_at(self.phys(child), level);
                F::set(&mut self.tables[table], index, link);
                sink.written(self.entry_phys(table, index), F::entry_size());
                child
            };
        }
        let last = path[F::LEVELS - 1];
        let index = Self::index_at(addr, F::LEVELS - 1);
        let at = self.entry_phys(last, index);
        let old = match sink.exchange(
            Self::entry_pointer(&mut self.tables[last], index),
            F::entry_size(),
            entry,
        ) {
            Some(old) => old,
            None => {
                let old = F::get(&self.tables[last], index);
                F::set(&mut self.tables[last], index, entry);
                old
            }
        };
        sink.written(at, F::entry_size());

        let mut freed_table = false;
        if entry == 0 {
            // Tables just below the root belong to the window, as every real root points at them.
            for level in (2..F::LEVELS).rev() {
                let table = path[level];
                if (0..F::ENTRIES).any(|slot| F::get(&self.tables[table], slot) != 0) {
                    break;
                }
                let parent = path[level - 1];
                let slot = Self::index_at(addr, level - 1);
                F::set(&mut self.tables[parent], slot, 0);
                sink.written(self.entry_phys(parent, slot), F::entry_size());
                self.owners[table] = FREE;
                freed_table = true;
            }
        }
        Ok(PageWrite { old, freed_table })
    }

    /// Where an entry is, for a sink that writes it itself: from the reference all of this has to the
    /// tables, so that what's written through it is written to what this borrowed.
    fn entry_pointer(table: &mut Table, index: usize) -> *mut u8 {
        table.0.as_mut_ptr().cast::<u8>().wrapping_add(index * F::entry_size())
    }

    /// See [`PageTables::change_page`].
    pub fn change_page(
        &mut self,
        root: usize,
        addr: usize,
        change: &mut dyn FnMut(u64) -> u64,
        sink: &mut impl TableSink,
    ) -> u64 {
        let mut table = root;
        for level in 0..F::LEVELS - 1 {
            let entry = F::get(&self.tables[table], Self::index_at(addr, level));
            if !F::is_table(entry, level) {
                return 0;
            }
            table = self.index_of(F::table_phys(entry));
        }
        let index = Self::index_at(addr, F::LEVELS - 1);
        let mut old = F::get(&self.tables[table], index);
        loop {
            if old == 0 {
                return 0;
            }
            let new = change(old);
            let entry = Self::entry_pointer(&mut self.tables[table], index);
            match sink.compare_exchange(entry, F::entry_size(), old, new) {
                Some(Ok(())) => break,
                // An MMU noted something in it meanwhile, which the new entry has to say too.
                Some(Err(found)) => old = found,
                None => {
                    F::set(&mut self.tables[table], index, new);
                    break;
                }
            }
        }
        sink.written(self.entry_phys(table, index), F::entry_size());
        old
    }

    /// What `addr` maps to: for checking, and for tests.
    pub fn translate(&self, root: usize, addr: usize) -> Option<(u64, Attr)> {
        let addr = addr as u64;
        let mut table = root;
        for level in 0..F::LEVELS {
            let shift = F::shift(level);
            let entry = F::get(&self.tables[table], (addr >> shift) as usize & (F::ENTRIES - 1));
            if !F::is_present(entry) {
                return None;
            }
            if !F::is_table(entry, level) {
                let (phys, attr) = F::decode_leaf(entry, level);
                return Some((phys + (addr & ((1 << shift) - 1)), attr));
            }
            table = self.index_of(F::table_phys(entry));
        }
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// An encoding with room for the attribute, in both shapes real formats take.
    struct Fmt<const LEVELS: usize, const FIRST_BLOCK: usize>;

    const PRESENT: u64 = 1;
    const TABLE: u64 = 2;
    const ATTR_SHIFT: u32 = 60;
    const ACCESSED_BIT: u32 = 2;
    const DIRTY_BIT: u32 = 3;

    fn attr_bits(attr: Attr) -> u64 {
        (attr as u64 + 1) << ATTR_SHIFT
    }

    fn attr_from(entry: u64) -> Attr {
        match entry >> ATTR_SHIFT {
            1 => Attr::KernelCode,
            2 => Attr::KernelReadOnly,
            3 => Attr::KernelData,
            4 => Attr::KernelDevice,
            5 => Attr::UserCode,
            6 => Attr::UserReadOnly,
            7 => Attr::UserData,
            other => panic!("bad attribute {other}"),
        }
    }

    const ADDR_MASK: u64 = 0x0fff_ffff_ffff_f000;

    impl<const LEVELS: usize, const FIRST_BLOCK: usize> Format for Fmt<LEVELS, FIRST_BLOCK> {
        const LEVELS: usize = LEVELS;
        const FIRST_BLOCK_LEVEL: usize = FIRST_BLOCK;

        fn table_entry(phys: u64) -> u64 {
            phys | PRESENT | TABLE
        }
        fn leaf_entry(phys: u64, _level: usize, attr: Attr) -> u64 {
            phys | PRESENT | attr_bits(attr)
        }
        fn is_table(entry: u64, _level: usize) -> bool {
            entry & TABLE != 0
        }
        fn is_present(entry: u64) -> bool {
            entry & PRESENT != 0
        }
        fn table_phys(entry: u64) -> u64 {
            entry & ADDR_MASK
        }
        fn split_entry(entry: u64, level: usize, index: usize) -> u64 {
            let child_size = 1u64 << shift_of(LEVELS, level + 1);
            (entry & !ADDR_MASK) | ((entry & ADDR_MASK) + index as u64 * child_size)
        }
        fn decode_leaf(entry: u64, _level: usize) -> (u64, Attr) {
            (entry & ADDR_MASK, attr_from(entry))
        }
        fn page_entry(phys: u64, attr: Attr, track: Track) -> u64 {
            phys | PRESENT
                | attr_bits(attr)
                | u64::from(track.accessed) << ACCESSED_BIT
                | u64::from(track.dirty) << DIRTY_BIT
        }
        fn page_track(entry: u64) -> Track {
            Track {
                accessed: entry >> ACCESSED_BIT & 1 != 0,
                dirty: entry >> DIRTY_BIT & 1 != 0,
            }
        }
        fn page_phys(entry: u64) -> u64 {
            entry & ADDR_MASK
        }
    }

    type X86Like = Fmt<4, 2>;
    type ArmLike = Fmt<3, 1>;
    const BASE: u64 = 0x10_0000_0000;
    const MIB2: usize = 2 * 1024 * 1024;

    struct Fixture {
        tables: Vec<Table>,
        owners: Vec<u16>,
    }

    fn fixture(tables: usize) -> Fixture {
        Fixture {
            tables: vec![Table::empty(); tables],
            owners: vec![FREE; tables],
        }
    }

    impl Fixture {
        fn pool<F: Format>(&mut self) -> Pool<'_, F> {
            Pool::new(&mut self.tables, &mut self.owners, BASE)
        }
    }

    fn check_identity_and_attr<F: Format>(pool: &Pool<F>, root: usize, start: usize, size: usize, attr: Attr) {
        let mut at = start;
        while at < start + size {
            assert_eq!(pool.translate(root, at), Some((at as u64, attr)), "at {at:#x}");
            at += PAGE_SIZE;
        }
    }

    #[test]
    fn nothing_is_mapped_until_asked() {
        let mut f = fixture(8);
        let mut p = f.pool::<X86Like>();
        let root = p.new_root(1).unwrap();
        assert_eq!(p.translate(root, 0x1000), None);
    }

    #[test]
    fn pages_map_exactly_the_requested_range() {
        let mut f = fixture(8);
        let mut p = f.pool::<X86Like>();
        let root = p.new_root(1).unwrap();
        p.map(root, 1, 0x20_3000, 0x2000, Attr::KernelData).unwrap();
        check_identity_and_attr(&p, root, 0x20_3000, 0x2000, Attr::KernelData);
        assert_eq!(p.translate(root, 0x20_2fff), None);
        assert_eq!(p.translate(root, 0x20_5000), None);
    }

    #[test]
    fn a_big_aligned_range_uses_blocks_rather_than_tables() {
        let mut f = fixture(4);
        let mut p = f.pool::<ArmLike>();
        let root = p.new_root(1).unwrap();
        let used_before = p.free_count();
        p.map(root, 1, 0x4000_0000, 64 * 1024 * 1024, Attr::KernelData).unwrap();
        assert_eq!(used_before - p.free_count(), 1, "one level-2 table of blocks is enough");
        check_identity_and_attr(&p, root, 0x4000_0000, 8 * PAGE_SIZE, Attr::KernelData);
    }

    #[test]
    fn splitting_a_block_keeps_the_rest_of_it() {
        let mut f = fixture(8);
        let mut p = f.pool::<ArmLike>();
        let root = p.new_root(1).unwrap();
        p.map(root, 1, 0x4000_0000, MIB2, Attr::KernelData).unwrap();
        p.map(root, 1, 0x4000_5000, PAGE_SIZE, Attr::KernelCode).unwrap();
        check_identity_and_attr(&p, root, 0x4000_5000, PAGE_SIZE, Attr::KernelCode);
        check_identity_and_attr(&p, root, 0x4000_0000, 0x5000, Attr::KernelData);
        check_identity_and_attr(&p, root, 0x4000_6000, MIB2 - 0x6000, Attr::KernelData);
    }

    #[test]
    fn a_clone_shares_until_it_changes_and_the_original_never_sees_the_change() {
        let mut f = fixture(16);
        let mut p = f.pool::<X86Like>();
        let base = p.new_root(1).unwrap();
        p.map(base, 1, 0x10_0000, 16 * PAGE_SIZE, Attr::KernelData).unwrap();
        p.map(base, 1, 0x4000_0000, MIB2, Attr::KernelDevice).unwrap();
        let free = p.free_count();
        let clone = p.clone_root(base, 2).unwrap();
        assert_eq!(free - p.free_count(), 1, "only the root is copied up front");
        p.map(clone, 2, 0x10_1000, PAGE_SIZE, Attr::UserData).unwrap();
        assert_eq!(p.translate(clone, 0x10_1000), Some((0x10_1000, Attr::UserData)));
        assert_eq!(p.translate(base, 0x10_1000), Some((0x10_1000, Attr::KernelData)));
        // Everything else still reads the same through the clone.
        check_identity_and_attr(&p, clone, 0x10_0000, PAGE_SIZE, Attr::KernelData);
        check_identity_and_attr(&p, clone, 0x4000_0000, PAGE_SIZE, Attr::KernelDevice);
    }

    #[test]
    fn freeing_a_clone_leaves_the_original_whole() {
        let mut f = fixture(16);
        let mut p = f.pool::<X86Like>();
        let base = p.new_root(1).unwrap();
        p.map(base, 1, 0x10_0000, 16 * PAGE_SIZE, Attr::KernelData).unwrap();
        let free = p.free_count();
        let clone = p.clone_root(base, 2).unwrap();
        p.map(clone, 2, 0x10_1000, PAGE_SIZE, Attr::UserData).unwrap();
        p.free_owner(2);
        assert_eq!(p.free_count(), free);
        check_identity_and_attr(&p, base, 0x10_0000, 16 * PAGE_SIZE, Attr::KernelData);
    }

    #[test]
    fn running_out_of_tables_is_an_error() {
        let mut f = fixture(2);
        let mut p = f.pool::<X86Like>();
        let root = p.new_root(1).unwrap();
        assert_eq!(p.map(root, 1, 0x20_0000, PAGE_SIZE, Attr::KernelData), Err(OutOfTables));
        assert_eq!(p.clone_root(root, 2), Err(OutOfTables));
    }

    #[test]
    fn renaming_an_owner_moves_all_its_tables() {
        let mut f = fixture(8);
        let mut p = f.pool::<X86Like>();
        let root = p.new_root(9).unwrap();
        p.map(root, 9, 0x20_0000, PAGE_SIZE, Attr::KernelData).unwrap();
        let free = p.free_count();
        p.rename_owner(9, 3);
        p.free_owner(9);
        assert_eq!(p.free_count(), free);
        p.free_owner(3);
        assert_eq!(p.free_count(), 8);
    }

    fn random_against_model<F: Format>(address_bits: u32, seed: u64) {
        let mut state = seed | 1;
        let mut rand = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let attrs = [
            Attr::KernelCode,
            Attr::KernelData,
            Attr::UserCode,
            Attr::UserData,
            Attr::UserReadOnly,
        ];
        let pages = 2048u64;
        let window = 1u64 << address_bits;
        for _ in 0..20 {
            let mut f = fixture(64);
            let mut p = f.pool::<F>();
            let start = rand(window / MIB2 as u64) as usize * MIB2;
            let base = p.new_root(1).unwrap();
            let mut base_model = vec![None; pages as usize];
            let write =
                |p: &mut Pool<F>, root, owner, model: &mut Vec<Option<Attr>>, rand: &mut dyn FnMut(u64) -> u64| {
                    let page = rand(pages - 1);
                    let limit = if rand(8) == 0 {
                        pages - page - 1
                    } else {
                        16.min(pages - page - 1)
                    };
                    let count = 1 + rand(limit);
                    let attr = attrs[rand(attrs.len() as u64) as usize];
                    let at = start + page as usize * PAGE_SIZE;
                    p.map(root, owner, at, count as usize * PAGE_SIZE, attr).unwrap();
                    for slot in &mut model[page as usize..(page + count) as usize] {
                        *slot = Some(attr);
                    }
                };
            for _ in 0..12 {
                write(&mut p, base, 1, &mut base_model, &mut rand);
            }
            let clone = p.clone_root(base, 2).unwrap();
            let mut clone_model = base_model.clone();
            for _ in 0..12 {
                write(&mut p, clone, 2, &mut clone_model, &mut rand);
            }
            for page in 0..pages as usize {
                let at = start + page * PAGE_SIZE;
                let want = |m: &Vec<Option<Attr>>| m[page].map(|a| (at as u64, a));
                assert_eq!(p.translate(base, at), want(&base_model), "base page {page}");
                assert_eq!(p.translate(clone, at), want(&clone_model), "clone page {page}");
            }
            p.free_owner(2);
            for (page, want) in base_model.iter().enumerate() {
                let at = start + page * PAGE_SIZE;
                assert_eq!(p.translate(base, at), want.map(|a| (at as u64, a)));
            }
        }
    }

    #[test]
    fn random_maps_match_a_page_by_page_model() {
        random_against_model::<X86Like>(47, 0xabc);
        random_against_model::<ArmLike>(39, 0xdef);
    }

    fn no_sink() -> impl TableSink {
        |_: u64, _: usize| {}
    }

    #[test]
    fn a_window_is_shared_by_every_root_given_it() {
        let mut f = fixture(16);
        let mut p = f.pool::<ArmLike>();
        const WINDOW: usize = 0x40_0000_0000;
        let shadow = p.new_root(7).unwrap();
        let mut sink = no_sink();
        PageTables::prepare_window(&mut p, shadow, 7, WINDOW, MIB2, &mut sink).unwrap();
        let a = p.new_root(1).unwrap();
        let b = p.new_root(1).unwrap();
        PageTables::share_window(&mut p, shadow, a, WINDOW, MIB2, &mut sink);
        PageTables::share_window(&mut p, shadow, b, WINDOW, MIB2, &mut sink);
        let entry = ArmLike::page_entry(0x5000, Attr::KernelData, Track::USED);
        p.write_page(shadow, 7, WINDOW + 0x3000, entry, &mut sink).unwrap();
        assert_eq!(p.read_page(a, WINDOW + 0x3000), entry);
        assert_eq!(p.read_page(b, WINDOW + 0x3000), entry);
        assert_eq!(p.read_page(a, WINDOW + 0x4000), 0);
        // A real root that isn't given it sees nothing.
        let c = p.new_root(1).unwrap();
        assert_eq!(p.read_page(c, WINDOW + 0x3000), 0);
        // Rebuilding a real root, as happens to the kernel's, doesn't touch the window.
        p.free_owner(1);
        assert_eq!(p.read_page(shadow, WINDOW + 0x3000), entry);
    }

    #[test]
    fn new_tables_are_told_of_before_what_links_to_them() {
        let mut f = fixture(8);
        let mut p = f.pool::<X86Like>();
        let shadow = p.new_root(7).unwrap();
        let shadow_phys = p.phys(shadow);
        let mut order = Vec::new();
        let mut sink = |phys: u64, len: usize| order.push((phys, len));
        let entry = X86Like::page_entry(0x5000, Attr::KernelData, Track::USED);
        p.write_page(shadow, 7, 0x80_0000_0000, entry, &mut sink).unwrap();
        // Three new tables, each announced whole and then linked from the table above, and the leaf.
        assert_eq!(order.len(), 7);
        assert_eq!(order[0], (p.phys(1), PAGE_SIZE));
        assert_eq!(order[1].0, shadow_phys + 8);
        assert_eq!(order[2], (p.phys(2), PAGE_SIZE));
        assert_eq!(order[3].0, p.phys(1));
        assert_eq!(order[4], (p.phys(3), PAGE_SIZE));
        assert_eq!(order[5].0, p.phys(2));
        assert_eq!(order[6].0, p.phys(3));
    }

    #[test]
    fn emptied_tables_go_back_but_the_windows_own_stay() {
        let mut f = fixture(8);
        let mut p = f.pool::<X86Like>();
        const WINDOW: usize = 0x80_0000_0000;
        let shadow = p.new_root(7).unwrap();
        let mut sink = no_sink();
        PageTables::prepare_window(&mut p, shadow, 7, WINDOW, MIB2, &mut sink).unwrap();
        let before = p.free_count();
        let entry = X86Like::page_entry(0x5000, Attr::KernelData, Track::USED);
        p.write_page(shadow, 7, WINDOW, entry, &mut sink).unwrap();
        p.write_page(shadow, 7, WINDOW + PAGE_SIZE, entry, &mut sink).unwrap();
        assert_eq!(before - p.free_count(), 2);
        let first = p.write_page(shadow, 7, WINDOW, 0, &mut sink).unwrap();
        assert_eq!((first.old, first.freed_table), (entry, false));
        let last = p.write_page(shadow, 7, WINDOW + PAGE_SIZE, 0, &mut sink).unwrap();
        assert_eq!((last.old, last.freed_table), (entry, true));
        assert_eq!(p.free_count(), before);
        // Nothing there to take away, and nothing made in the attempt.
        let none = p.write_page(shadow, 7, WINDOW + 0x4000_0000, 0, &mut sink).unwrap();
        assert_eq!((none.old, none.freed_table), (0, false));
        assert_eq!(p.free_count(), before);
    }

    /// A driver with several CPUs, whose MMUs write entries too: it swaps an entry itself, and another
    /// CPU set the dirty bit after anything here could have read it.
    struct Swapping {
        asked: Vec<(usize, u64)>,
        found: u64,
    }

    impl TableSink for Swapping {
        fn written(&mut self, _phys: u64, _len: usize) {}
        fn exchange(&mut self, _entry: *mut u8, len: usize, new: u64) -> Option<u64> {
            self.asked.push((len, new));
            Some(self.found)
        }
    }

    #[test]
    fn what_an_entry_last_said_is_what_the_exchange_found_there() {
        let mut f = fixture(8);
        let mut p = f.pool::<X86Like>();
        const WINDOW: usize = 0x80_0000_0000;
        let shadow = p.new_root(7).unwrap();
        let clean = X86Like::page_entry(
            0x5000,
            Attr::KernelData,
            Track {
                accessed: true,
                dirty: false,
            },
        );
        let dirty = X86Like::page_entry(0x5000, Attr::KernelData, Track::USED);
        assert_ne!(clean, dirty);
        p.write_page(shadow, 7, WINDOW, clean, &mut no_sink()).unwrap();
        let mut sink = Swapping {
            asked: Vec::new(),
            found: dirty,
        };
        let wrote = p.write_page(shadow, 7, WINDOW, 0, &mut sink).unwrap();
        assert_eq!(wrote.old, dirty, "not what a read before the write would have said");
        assert!(X86Like::page_track(wrote.old).dirty);
        // Once, for the page's own entry, with what was to go there.
        assert_eq!(sink.asked.len(), 1);
        assert_eq!(sink.asked[0], (8, 0));
    }

    fn read_only_keeping_track(old: u64) -> u64 {
        X86Like::page_entry(X86Like::page_phys(old), Attr::KernelReadOnly, X86Like::page_track(old))
    }

    #[test]
    fn an_entry_changes_in_place_and_says_what_it_said() {
        let mut f = fixture(8);
        let mut p = f.pool::<X86Like>();
        const WINDOW: usize = 0x80_0000_0000;
        let shadow = p.new_root(7).unwrap();
        let before = X86Like::page_entry(0x5000, Attr::KernelData, Track::USED);
        p.write_page(shadow, 7, WINDOW, before, &mut no_sink()).unwrap();
        let mut told = Vec::new();
        let old = p.change_page(shadow, WINDOW, &mut read_only_keeping_track, &mut |phys, len| {
            told.push((phys, len))
        });
        assert_eq!(old, before);
        assert_eq!(p.read_page(shadow, WINDOW), read_only_keeping_track(before));
        assert_eq!(told.len(), 1, "the hardware hears of the one entry");
        // Where there's nothing, nothing is made, and nothing asked.
        let mut never = |_: u64| -> u64 { panic!("nothing to change") };
        assert_eq!(p.change_page(shadow, WINDOW + PAGE_SIZE, &mut never, &mut no_sink()), 0);
        assert_eq!(p.change_page(shadow, WINDOW + (1 << 30), &mut never, &mut no_sink()), 0);
        assert_eq!(p.read_page(shadow, WINDOW + PAGE_SIZE), 0);
    }

    /// A driver with several CPUs, for a change: the entry as the hardware has it, which another CPU's
    /// MMU writes to just before each of the first attempts, and everything it was ever made to say.
    struct Racing {
        memory: u64,
        mmu_writes: Vec<u64>,
        said: Vec<u64>,
    }

    impl TableSink for Racing {
        fn written(&mut self, _phys: u64, _len: usize) {}
        fn compare_exchange(&mut self, _entry: *mut u8, len: usize, old: u64, new: u64) -> Option<Result<(), u64>> {
            assert_eq!(len, 8);
            if let Some(noted) = self.mmu_writes.pop() {
                self.memory = noted;
            }
            if self.memory != old {
                return Some(Err(self.memory));
            }
            self.memory = new;
            self.said.push(new);
            Some(Ok(()))
        }
    }

    #[test]
    fn a_change_keeps_what_another_cpu_noted_in_the_entry_meanwhile_and_never_takes_it_away() {
        let mut f = fixture(8);
        let mut p = f.pool::<X86Like>();
        const WINDOW: usize = 0x80_0000_0000;
        let shadow = p.new_root(7).unwrap();
        let fresh = X86Like::page_entry(
            0x5000,
            Attr::KernelData,
            Track {
                accessed: false,
                dirty: false,
            },
        );
        let accessed = X86Like::page_entry(
            0x5000,
            Attr::KernelData,
            Track {
                accessed: true,
                dirty: false,
            },
        );
        let dirty = X86Like::page_entry(0x5000, Attr::KernelData, Track::USED);
        p.write_page(shadow, 7, WINDOW, fresh, &mut no_sink()).unwrap();
        // Read, then written, each just as the change was about to go in.
        let mut sink = Racing {
            memory: fresh,
            mmu_writes: vec![dirty, accessed],
            said: Vec::new(),
        };
        let mut asked = Vec::new();
        let old = p.change_page(
            shadow,
            WINDOW,
            &mut |old| {
                asked.push(old);
                read_only_keeping_track(old)
            },
            &mut sink,
        );
        assert_eq!(asked, [fresh, accessed, dirty], "asked again for each time it lost");
        assert_eq!(old, dirty, "its last moment, with the write in it");
        assert!(X86Like::page_track(old).dirty);
        // Once, and to something: a walk on another CPU never found the page gone.
        assert_eq!(sink.said, [read_only_keeping_track(dirty)]);
        assert_eq!(sink.memory, read_only_keeping_track(dirty));
    }

    #[test]
    fn running_out_of_tables_in_a_window_changes_nothing_visible() {
        let mut f = fixture(3);
        let mut p = f.pool::<X86Like>();
        let shadow = p.new_root(7).unwrap();
        let mut sink = no_sink();
        let entry = X86Like::page_entry(0x5000, Attr::KernelData, Track::USED);
        assert_eq!(
            p.write_page(shadow, 7, 0x80_0000_0000, entry, &mut sink),
            Err(OutOfTables)
        );
        assert_eq!(p.read_page(shadow, 0x80_0000_0000), 0);
    }

    /// Random map, change and unmap against a model, in a window, checking after each step that
    /// every translation is what was asked for, and that exactly the tables in use are in use.
    pub(crate) fn window_against_model<F: Format>(window: usize, pages: usize, seed: u64) {
        let mut state = seed | 1;
        let mut rand = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut f = fixture(40);
        // Low enough for formats whose entries are 32 bits.
        let mut p = Pool::<F>::new(&mut f.tables, &mut f.owners, 0x4000_0000);
        let shadow = p.new_root(7).unwrap();
        let mut sink = |_: u64, _: usize| {};
        PageTables::prepare_window(&mut p, shadow, 7, window, pages * PAGE_SIZE, &mut sink).unwrap();
        let real = p.new_root(1).unwrap();
        PageTables::share_window(&mut p, shadow, real, window, pages * PAGE_SIZE, &mut sink);
        let empty_free = p.free_count();
        let attrs = [Attr::KernelData, Attr::UserData, Attr::UserReadOnly, Attr::UserCode];
        let mut model: Vec<u64> = vec![0; pages];
        for step in 0..6000 {
            // A cluster now and then, so that tables fill and empty.
            let page = if rand(3) == 0 {
                rand(8) as usize * 512 % pages + rand(4) as usize
            } else {
                rand(pages as u64) as usize
            };
            let page = page % pages;
            let at = window + page * PAGE_SIZE;
            let want = if rand(2) == 0 {
                0
            } else {
                let track = Track {
                    accessed: rand(2) == 0,
                    dirty: rand(2) == 0,
                };
                F::page_entry(
                    rand(0x10000) * PAGE_SIZE as u64 + 0x1000_0000,
                    attrs[rand(4) as usize],
                    track,
                )
            };
            let wrote = p.write_page(shadow, 7, at, want, &mut sink).unwrap();
            assert_eq!(wrote.old, model[page], "step {step}");
            model[page] = want;
            if step % 512 == 0 {
                for (page, &want) in model.iter().enumerate() {
                    assert_eq!(p.read_page(real, window + page * PAGE_SIZE), want, "page {page}");
                    if want != 0 {
                        let track = F::page_track(want);
                        assert_eq!(
                            F::page_entry(F::page_phys(want), F::decode_leaf(want, F::LEVELS - 1).1, track),
                            want
                        );
                    }
                }
            }
        }
        for page in 0..pages {
            p.write_page(shadow, 7, window + page * PAGE_SIZE, 0, &mut sink)
                .unwrap();
        }
        assert_eq!(p.free_count(), empty_free, "tables go when they're empty");
    }

    #[test]
    fn random_changes_to_a_window_match_a_model() {
        window_against_model::<X86Like>(0x80_0000_0000, 4096, 0x1234);
        window_against_model::<ArmLike>(0x40_0000_0000, 4096, 0x5678);
    }
}
