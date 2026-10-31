//! Multi-level page tables, built from a fixed pool in safe code.
//!
//! Tables are identity mapped and live in a pool, so the only pointers here are entries,
//! and they're just numbers: a table's address gives its index in the pool. Each table
//! has an owner, which is what lets a domain's map start as a copy of the kernel's, sharing
//! whatever it doesn't change. A table is copied the first time an owner has to change it.
//!
//! The architecture only supplies an encoding, through [`Format`], so the walking and
//! splitting can be tested on the host against a model.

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

    fn table_entry(phys: u64) -> u64;
    fn leaf_entry(phys: u64, level: usize, attr: Attr) -> u64;
    fn is_table(entry: u64, level: usize) -> bool;
    fn is_present(entry: u64) -> bool;
    fn table_phys(entry: u64) -> u64;
    /// What the `index`-th entry of a table replacing the block `entry` must be.
    fn split_entry(entry: u64, level: usize, index: usize) -> u64;
    /// Where a leaf entry maps to, and with what.
    fn decode_leaf(entry: u64, level: usize) -> (u64, Attr);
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
        self.tables[index] = Table::empty();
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
            let shift = shift_of(F::LEVELS, level);
            let size = 1u64 << shift;
            let index = (at >> shift) as usize & (ENTRIES - 1);
            if level >= F::FIRST_BLOCK_LEVEL && at.is_multiple_of(size) && end - at >= size {
                self.tables[table].0[index] = F::leaf_entry(at, level, attr);
                return Ok(size);
            }
            table = self.descend(table, owner, index, level)?;
        }
        unreachable!("the last level's leaf always fits a page-aligned request");
    }

    /// The table below an entry, made private to `owner` and created or split as needed.
    fn descend(&mut self, table: usize, owner: u16, index: usize, level: usize) -> Result<usize, OutOfTables> {
        let entry = self.tables[table].0[index];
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
                for slot in 0..ENTRIES {
                    self.tables[fresh].0[slot] = F::split_entry(entry, level, slot);
                }
            }
            fresh
        };
        self.tables[table].0[index] = F::table_entry(self.phys(child));
        Ok(child)
    }

    /// What `addr` maps to: for checking, and for tests.
    pub fn translate(&self, root: usize, addr: usize) -> Option<(u64, Attr)> {
        let addr = addr as u64;
        let mut table = root;
        for level in 0..F::LEVELS {
            let shift = shift_of(F::LEVELS, level);
            let entry = self.tables[table].0[(addr >> shift) as usize & (ENTRIES - 1)];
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
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// An encoding with room for the attribute, in both shapes real formats take.
    struct Fmt<const LEVELS: usize, const FIRST_BLOCK: usize>;

    const PRESENT: u64 = 1;
    const TABLE: u64 = 2;
    const ATTR_SHIFT: u32 = 60;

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
}
