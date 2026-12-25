//! ARMv7-A short-descriptor page tables, built from fixed pools in safe code.
//!
//! The same job as [`crate::pagetable`], but these don't have its shape: a root is 16 KiB and
//! covers 1 MiB per entry, a table below it is 1 KiB and covers 4 KiB per entry, and entries are
//! 32 bits. So a root is 4096 entries, each a section or a table of 256 small pages, and those two
//! sizes of table are in pools of their own, where one can never fragment the other.
//!
//! Tables are identity mapped, and an owner makes its own copy of a table the first time it changes
//! one, as in [`crate::pagetable`], which has the rest of the story.
//!
//! Everything's in domain 0, with the access flag, TEX remap and PXN all unused. So execution by
//! the kernel of what user mode may also run is left to the kernel, and an A9, which has no PXN,
//! works like the others. What the kernel may run is read-only to it, and user mode can run nothing
//! it can't read. RAM is Normal write-back, non-shareable: this kernel runs on one CPU, and that's
//! what keeps exclusive accesses to the CPU's own monitor, not depending on a system's global one,
//! and caching independent of `ACTLR.SMP`, without which an A9 wouldn't cache shareable memory.

use crate::pagetable::{Attr, FREE, OutOfTables, PAGE_SIZE, PageTables, PageWrite, TableSink, Track};

pub const ROOT_ENTRIES: usize = 4096;
pub const ROOT_SIZE: usize = ROOT_ENTRIES * 4;
pub const TABLE_ENTRIES: usize = 256;
pub const TABLE_SIZE: usize = TABLE_ENTRIES * 4;
pub const SECTION_SIZE: usize = 1 << SECTION_SHIFT;
const SECTION_SHIFT: u32 = 20;

/// A first-level table.
#[derive(Clone, Copy)]
#[repr(C, align(16384))]
pub struct Root(pub [u32; ROOT_ENTRIES]);

/// A second-level table.
#[derive(Clone, Copy)]
#[repr(C, align(1024))]
pub struct Table(pub [u32; TABLE_ENTRIES]);

impl Root {
    pub const fn empty() -> Self {
        Self([0; ROOT_ENTRIES])
    }
}

impl Table {
    pub const fn empty() -> Self {
        Self([0; TABLE_ENTRIES])
    }
}

const KIND_MASK: u32 = 0b11;
const KIND_TABLE: u32 = 0b01;
const KIND_SECTION: u32 = 0b10;
const TABLE_ADDRESS: u32 = !(TABLE_SIZE as u32 - 1);
const SECTION_ADDRESS: u32 = !(SECTION_SIZE as u32 - 1);
const PAGE_ADDRESS: u32 = !(PAGE_SIZE as u32 - 1);

/// The fields of a leaf, however it's laid out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Fields {
    /// C and B, then TEX.
    memory: u32,
    /// AP[1:0], then APX.
    access: u32,
    execute_never: bool,
}

const MEMORY_DEVICE: u32 = 0b00001;
const MEMORY_NORMAL_WRITE_BACK: u32 = 0b00111;
/// Privileged only.
const ACCESS_KERNEL_WRITE: u32 = 0b001;
const ACCESS_KERNEL_READ: u32 = 0b101;
const ACCESS_ALL_WRITE: u32 = 0b011;
const ACCESS_ALL_READ: u32 = 0b111;

fn fields_of(attr: Attr) -> Fields {
    let (memory, access, execute_never) = match attr {
        Attr::KernelCode => (MEMORY_NORMAL_WRITE_BACK, ACCESS_KERNEL_READ, false),
        Attr::KernelReadOnly => (MEMORY_NORMAL_WRITE_BACK, ACCESS_KERNEL_READ, true),
        Attr::KernelData => (MEMORY_NORMAL_WRITE_BACK, ACCESS_KERNEL_WRITE, true),
        Attr::KernelDevice => (MEMORY_DEVICE, ACCESS_KERNEL_WRITE, true),
        Attr::UserCode => (MEMORY_NORMAL_WRITE_BACK, ACCESS_ALL_READ, false),
        Attr::UserReadOnly => (MEMORY_NORMAL_WRITE_BACK, ACCESS_ALL_READ, true),
        Attr::UserData => (MEMORY_NORMAL_WRITE_BACK, ACCESS_ALL_WRITE, true),
    };
    Fields {
        memory,
        access,
        execute_never,
    }
}

fn attr_of(fields: Fields) -> Attr {
    match (fields.access, fields.execute_never, fields.memory) {
        (ACCESS_KERNEL_READ, false, _) => Attr::KernelCode,
        (ACCESS_KERNEL_READ, true, _) => Attr::KernelReadOnly,
        (ACCESS_KERNEL_WRITE, _, MEMORY_DEVICE) => Attr::KernelDevice,
        (ACCESS_KERNEL_WRITE, _, _) => Attr::KernelData,
        (ACCESS_ALL_READ, false, _) => Attr::UserCode,
        (ACCESS_ALL_READ, true, _) => Attr::UserReadOnly,
        _ => Attr::UserData,
    }
}

// A section: address, S (16, clear), APX (15), TEX (12), AP (10), domain (5, zero), XN (4),
// C and B (2), and the kind.
fn section_entry(address: u32, fields: Fields) -> u32 {
    (address & SECTION_ADDRESS)
        | (fields.access >> 2) << 15
        | (fields.memory >> 2) << 12
        | (fields.access & 0b11) << 10
        | u32::from(fields.execute_never) << 4
        | (fields.memory & 0b11) << 2
        | KIND_SECTION
}

fn section_fields(entry: u32) -> Fields {
    Fields {
        memory: (entry >> 12 & 0b111) << 2 | (entry >> 2 & 0b11),
        access: (entry >> 15 & 1) << 2 | (entry >> 10 & 0b11),
        execute_never: entry >> 4 & 1 != 0,
    }
}

// A small page: address, S (10, clear), APX (9), TEX (6), AP (4), C and B (2), a one, and XN.
fn page_entry(address: u32, fields: Fields) -> u32 {
    (address & PAGE_ADDRESS)
        | (fields.access >> 2) << 9
        | (fields.memory >> 2) << 6
        | (fields.access & 0b11) << 4
        | (fields.memory & 0b11) << 2
        | 0b10
        | u32::from(fields.execute_never)
}

fn page_fields(entry: u32) -> Fields {
    Fields {
        memory: (entry >> 6 & 0b111) << 2 | (entry >> 2 & 0b11),
        access: (entry >> 9 & 1) << 2 | (entry >> 4 & 0b11),
        execute_never: entry & 1 != 0,
    }
}

/// An unwritten page that may be written is mapped read-only, so the first write faults: this format
/// has no dirty bit that the hardware keeps. What's left of an unused one has the kind bits clear, so
/// any access faults, and the same for its accessed bit.
fn track_fields(attr: Attr, track: Track) -> Fields {
    let mut fields = fields_of(attr);
    if !track.dirty {
        fields.access = match fields.access {
            ACCESS_KERNEL_WRITE => ACCESS_KERNEL_READ,
            ACCESS_ALL_WRITE => ACCESS_ALL_READ,
            other => other,
        };
    }
    fields
}

/// The pools, with the second-level tables at `tables_base` in the address space, and one owner per table.
pub struct ShortPool<'a> {
    roots: &'a mut [Root],
    root_owners: &'a mut [u16],
    tables: &'a mut [Table],
    table_owners: &'a mut [u16],
    tables_base: u64,
}

impl<'a> ShortPool<'a> {
    pub fn new(
        roots: &'a mut [Root],
        root_owners: &'a mut [u16],
        tables: &'a mut [Table],
        table_owners: &'a mut [u16],
        tables_base: u64,
    ) -> Self {
        assert_eq!(roots.len(), root_owners.len());
        assert_eq!(tables.len(), table_owners.len());
        Self {
            roots,
            root_owners,
            tables,
            table_owners,
            tables_base,
        }
    }

    /// The address to hand the hardware for a root.
    pub fn root_phys(roots_base: u64, root: usize) -> u64 {
        roots_base + (root * ROOT_SIZE) as u64
    }

    fn table_entry(&self, table: usize) -> u32 {
        (self.tables_base + (table * TABLE_SIZE) as u64) as u32 | KIND_TABLE
    }

    fn table_of(&self, entry: u32) -> usize {
        ((u64::from(entry & TABLE_ADDRESS) - self.tables_base) / TABLE_SIZE as u64) as usize
    }

    fn allocate_table(&mut self, owner: u16) -> Result<usize, OutOfTables> {
        let index = self.table_owners.iter().position(|o| *o == FREE).ok_or(OutOfTables)?;
        self.table_owners[index] = owner;
        self.tables[index] = Table::empty();
        Ok(index)
    }

    fn allocate_root(&mut self, owner: u16) -> Result<usize, OutOfTables> {
        let index = self.root_owners.iter().position(|o| *o == FREE).ok_or(OutOfTables)?;
        self.root_owners[index] = owner;
        Ok(index)
    }

    /// The table of small pages for the MiB at `section`, made private to `owner`, and created or
    /// split from a section as needed.
    fn descend(&mut self, root: usize, owner: u16, section: usize) -> Result<usize, OutOfTables> {
        let entry = self.roots[root].0[section];
        let child = match entry & KIND_MASK {
            KIND_TABLE => {
                let child = self.table_of(entry);
                if self.table_owners[child] == owner {
                    return Ok(child);
                }
                let copy = self.allocate_table(owner)?;
                self.tables[copy] = self.tables[child];
                copy
            }
            KIND_SECTION => {
                let fresh = self.allocate_table(owner)?;
                let fields = section_fields(entry);
                let base = entry & SECTION_ADDRESS;
                for (slot, page) in self.tables[fresh].0.iter_mut().enumerate() {
                    *page = page_entry(base + (slot * PAGE_SIZE) as u32, fields);
                }
                fresh
            }
            _ => self.allocate_table(owner)?,
        };
        self.roots[root].0[section] = self.table_entry(child);
        Ok(child)
    }

    /// What `addr` maps to: for checking, and for tests.
    pub fn translate(&self, root: usize, addr: usize) -> Option<(u64, Attr)> {
        let entry = self.roots[root].0[addr >> SECTION_SHIFT];
        match entry & KIND_MASK {
            KIND_SECTION => {
                let phys = u64::from(entry & SECTION_ADDRESS) + (addr & (SECTION_SIZE - 1)) as u64;
                Some((phys, attr_of(section_fields(entry))))
            }
            KIND_TABLE => {
                let page = self.tables[self.table_of(entry)].0[(addr >> 12) & (TABLE_ENTRIES - 1)];
                if page & 0b10 == 0 {
                    return None;
                }
                let phys = u64::from(page & PAGE_ADDRESS) + (addr & (PAGE_SIZE - 1)) as u64;
                Some((phys, attr_of(page_fields(page))))
            }
            _ => None,
        }
    }

    /// How many tables below the root are unused.
    pub fn free_tables(&self) -> usize {
        self.table_owners.iter().filter(|o| **o == FREE).count()
    }
}

impl PageTables for ShortPool<'_> {
    fn new_root(&mut self, owner: u16) -> Result<usize, OutOfTables> {
        let root = self.allocate_root(owner)?;
        self.roots[root] = Root::empty();
        Ok(root)
    }

    fn clone_root(&mut self, from: usize, owner: u16) -> Result<usize, OutOfTables> {
        let root = self.allocate_root(owner)?;
        self.roots[root] = self.roots[from];
        Ok(root)
    }

    fn free_owner(&mut self, owner: u16) {
        let owners = self.root_owners.iter_mut().chain(self.table_owners.iter_mut());
        for slot in owners.filter(|o| **o == owner) {
            *slot = FREE;
        }
    }

    fn rename_owner(&mut self, from: u16, to: u16) {
        let owners = self.root_owners.iter_mut().chain(self.table_owners.iter_mut());
        for slot in owners.filter(|o| **o == from) {
            *slot = to;
        }
    }

    /// Maps `start..start + size` to itself. Both must be multiples of a page. A partial failure
    /// leaves the owner's map half changed, so callers build on a spare owner.
    fn map(&mut self, root: usize, owner: u16, start: usize, size: usize, attr: Attr) -> Result<(), OutOfTables> {
        let fields = fields_of(attr);
        // In 64 bits, as this can end right at the top of the address space.
        let mut at = start as u64;
        let end = at + size as u64;
        while at < end {
            let section = (at >> SECTION_SHIFT) as usize;
            if at.is_multiple_of(SECTION_SIZE as u64) && end - at >= SECTION_SIZE as u64 {
                self.roots[root].0[section] = section_entry(at as u32, fields);
                at += SECTION_SIZE as u64;
            } else {
                let table = self.descend(root, owner, section)?;
                let slot = (at >> 12) as usize & (TABLE_ENTRIES - 1);
                self.tables[table].0[slot] = page_entry(at as u32, fields);
                at += PAGE_SIZE as u64;
            }
        }
        Ok(())
    }

    fn root_entry_size() -> usize {
        SECTION_SIZE
    }

    /// Root entries aren't told to `sink`: whoever calls this cleans all of the tables afterwards.
    fn prepare_window(
        &mut self,
        root: usize,
        owner: u16,
        start: usize,
        size: usize,
        _sink: &mut impl TableSink,
    ) -> Result<(), OutOfTables> {
        for section in (start >> SECTION_SHIFT)..((start + size - 1) >> SECTION_SHIFT) + 1 {
            self.descend(root, owner, section)?;
        }
        Ok(())
    }

    /// As for `prepare_window`.
    fn share_window(&mut self, from: usize, to: usize, start: usize, size: usize, _sink: &mut impl TableSink) {
        for section in (start >> SECTION_SHIFT)..((start + size - 1) >> SECTION_SHIFT) + 1 {
            self.roots[to].0[section] = self.roots[from].0[section];
        }
    }

    fn read_page(&self, root: usize, addr: usize) -> u64 {
        let entry = self.roots[root].0[addr >> SECTION_SHIFT];
        if entry & KIND_MASK != KIND_TABLE {
            return 0;
        }
        u64::from(self.tables[self.table_of(entry)].0[(addr >> 12) & (TABLE_ENTRIES - 1)])
    }

    /// There's only one level of tables below a root, which belong to the window, so nothing's ever
    /// made here or freed.
    fn write_page(
        &mut self,
        root: usize,
        _owner: u16,
        addr: usize,
        entry: u64,
        sink: &mut impl TableSink,
    ) -> Result<PageWrite, OutOfTables> {
        let section = self.roots[root].0[addr >> SECTION_SHIFT];
        assert!(section & KIND_MASK == KIND_TABLE, "an address outside any window");
        let table = self.table_of(section);
        let slot = (addr >> 12) & (TABLE_ENTRIES - 1);
        let old = self.tables[table].0[slot];
        self.tables[table].0[slot] = entry as u32;
        sink.written(self.tables_base + (table * TABLE_SIZE + slot * 4) as u64, 4);
        Ok(PageWrite {
            old: u64::from(old),
            freed_table: false,
        })
    }

    /// Nothing but this writes entries, as no MMU of this kind notes anything in them, so a read and a
    /// write are one step as far as anything else can tell.
    fn change_page(
        &mut self,
        root: usize,
        addr: usize,
        change: &mut dyn FnMut(u64) -> u64,
        sink: &mut impl TableSink,
    ) -> u64 {
        let section = self.roots[root].0[addr >> SECTION_SHIFT];
        if section & KIND_MASK != KIND_TABLE {
            return 0;
        }
        let table = self.table_of(section);
        let slot = (addr >> 12) & (TABLE_ENTRIES - 1);
        let old = self.tables[table].0[slot];
        if old == 0 {
            return 0;
        }
        self.tables[table].0[slot] = change(u64::from(old)) as u32;
        sink.written(self.tables_base + (table * TABLE_SIZE + slot * 4) as u64, 4);
        u64::from(old)
    }

    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64 {
        let entry = page_entry(phys as u32, track_fields(attr, track));
        u64::from(if track.accessed { entry } else { entry & !KIND_MASK })
    }

    fn page_track(entry: u64) -> Track {
        let entry = entry as u32;
        Track {
            accessed: entry & KIND_MASK != 0,
            dirty: entry >> 9 & 1 == 0,
        }
    }

    fn page_phys(entry: u64) -> u64 {
        u64::from(entry as u32 & PAGE_ADDRESS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::vec;
    use std::vec::Vec;

    const TABLES_BASE: u64 = 0x4020_0000;

    struct Storage {
        roots: Vec<Root>,
        root_owners: Vec<u16>,
        tables: Vec<Table>,
        table_owners: Vec<u16>,
    }

    impl Storage {
        fn new(roots: usize, tables: usize) -> Self {
            Self {
                roots: vec![Root::empty(); roots],
                root_owners: vec![FREE; roots],
                tables: vec![Table::empty(); tables],
                table_owners: vec![FREE; tables],
            }
        }

        fn pool(&mut self) -> ShortPool<'_> {
            ShortPool::new(
                &mut self.roots,
                &mut self.root_owners,
                &mut self.tables,
                &mut self.table_owners,
                TABLES_BASE,
            )
        }
    }

    const ALL_ATTRS: [Attr; 7] = [
        Attr::KernelCode,
        Attr::KernelReadOnly,
        Attr::KernelData,
        Attr::KernelDevice,
        Attr::UserCode,
        Attr::UserReadOnly,
        Attr::UserData,
    ];

    /// Against the architecture's own tables, not this code's.
    #[test]
    fn sections_are_encoded_as_the_architecture_says() {
        let at = 0x4030_0000;
        // Kernel code: privileged read-only (APX, AP=01), write-back (TEX=001, CB=11), executable.
        assert_eq!(
            section_entry(at, fields_of(Attr::KernelCode)),
            at | 1 << 15 | 1 << 12 | 1 << 10 | 0b11 << 2 | 0b10
        );
        // Kernel data: privileged read-write, never executable.
        assert_eq!(
            section_entry(at, fields_of(Attr::KernelData)),
            at | 1 << 12 | 1 << 10 | 1 << 4 | 0b11 << 2 | 0b10
        );
        // Devices: shareable device (TEX=000, CB=01), never executable.
        assert_eq!(
            section_entry(at, fields_of(Attr::KernelDevice)),
            at | 1 << 10 | 1 << 4 | 0b01 << 2 | 0b10
        );
        // User data: AP=11, never executable.
        assert_eq!(
            section_entry(at, fields_of(Attr::UserData)),
            at | 1 << 12 | 0b11 << 10 | 1 << 4 | 0b11 << 2 | 0b10
        );
        // User code: read-only to all (APX, AP=11), executable.
        assert_eq!(
            section_entry(at, fields_of(Attr::UserCode)),
            at | 1 << 15 | 1 << 12 | 0b11 << 10 | 0b11 << 2 | 0b10
        );
    }

    #[test]
    fn pages_are_encoded_as_the_architecture_says() {
        let at = 0x4030_1000;
        assert_eq!(
            page_entry(at, fields_of(Attr::KernelCode)),
            at | 1 << 9 | 1 << 6 | 1 << 4 | 0b11 << 2 | 0b10
        );
        assert_eq!(
            page_entry(at, fields_of(Attr::KernelData)),
            at | 1 << 6 | 1 << 4 | 0b11 << 2 | 0b10 | 1
        );
        assert_eq!(
            page_entry(at, fields_of(Attr::KernelDevice)),
            at | 1 << 4 | 0b01 << 2 | 0b10 | 1
        );
        assert_eq!(
            page_entry(at, fields_of(Attr::UserData)),
            at | 1 << 6 | 0b11 << 4 | 0b11 << 2 | 0b10 | 1
        );
        assert_eq!(
            page_entry(at, fields_of(Attr::UserCode)),
            at | 1 << 9 | 1 << 6 | 0b11 << 4 | 0b11 << 2 | 0b10
        );
    }

    #[test]
    fn attributes_survive_encoding_in_both_shapes() {
        for attr in ALL_ATTRS {
            assert_eq!(attr_of(section_fields(section_entry(0, fields_of(attr)))), attr);
            assert_eq!(attr_of(page_fields(page_entry(0, fields_of(attr)))), attr);
        }
    }

    #[test]
    fn a_table_entry_points_at_its_table_in_domain_zero() {
        let mut s = Storage::new(1, 2);
        let mut pool = s.pool();
        let root = pool.new_root(1).unwrap();
        pool.map(root, 1, 0x4000_0000, PAGE_SIZE, Attr::KernelData).unwrap();
        assert_eq!(pool.roots[root].0[0x400], TABLES_BASE as u32 | 0b01);
    }

    #[test]
    fn whole_mebibytes_are_sections_and_take_no_tables() {
        let mut s = Storage::new(1, 1);
        let mut pool = s.pool();
        let root = pool.new_root(1).unwrap();
        pool.map(root, 1, 0x4000_0000, 16 * SECTION_SIZE, Attr::KernelData)
            .unwrap();
        assert_eq!(pool.free_tables(), 1);
        assert_eq!(pool.translate(root, 0x40ff_f123), Some((0x40ff_f123, Attr::KernelData)));
        assert_eq!(pool.translate(root, 0x4100_0000), None);
    }

    #[test]
    fn mapping_a_page_in_a_section_splits_it_and_keeps_the_rest() {
        let mut s = Storage::new(1, 1);
        let mut pool = s.pool();
        let root = pool.new_root(1).unwrap();
        pool.map(root, 1, 0x4000_0000, SECTION_SIZE, Attr::KernelData).unwrap();
        pool.map(root, 1, 0x4001_0000, PAGE_SIZE, Attr::KernelCode).unwrap();
        assert_eq!(pool.translate(root, 0x4001_0010), Some((0x4001_0010, Attr::KernelCode)));
        assert_eq!(pool.translate(root, 0x4000_0fff), Some((0x4000_0fff, Attr::KernelData)));
        assert_eq!(pool.translate(root, 0x400f_f000), Some((0x400f_f000, Attr::KernelData)));
    }

    #[test]
    fn an_unmapped_page_beside_a_mapped_one_is_absent() {
        let mut s = Storage::new(1, 1);
        let mut pool = s.pool();
        let root = pool.new_root(1).unwrap();
        pool.map(root, 1, 0x1000, PAGE_SIZE, Attr::KernelData).unwrap();
        assert_eq!(pool.translate(root, 0x1000), Some((0x1000, Attr::KernelData)));
        assert_eq!(pool.translate(root, 0), None);
        assert_eq!(pool.translate(root, 0x2000), None);
    }

    #[test]
    fn a_clone_shares_until_it_changes_and_then_never_touches_the_original() {
        let mut s = Storage::new(2, 3);
        let mut pool = s.pool();
        let kernel = pool.new_root(1).unwrap();
        pool.map(kernel, 1, 0x4000_0000, PAGE_SIZE, Attr::KernelCode).unwrap();
        pool.map(kernel, 1, 0x4000_1000, PAGE_SIZE, Attr::KernelData).unwrap();
        let free = pool.free_tables();
        let domain = pool.clone_root(kernel, 2).unwrap();
        assert_eq!(pool.free_tables(), free, "nothing's copied until it has to be");
        pool.map(domain, 2, 0x4000_1000, PAGE_SIZE, Attr::UserData).unwrap();
        assert_eq!(pool.free_tables(), free - 1);
        assert_eq!(pool.translate(domain, 0x4000_1000), Some((0x4000_1000, Attr::UserData)));
        assert_eq!(
            pool.translate(domain, 0x4000_0000),
            Some((0x4000_0000, Attr::KernelCode))
        );
        assert_eq!(
            pool.translate(kernel, 0x4000_1000),
            Some((0x4000_1000, Attr::KernelData))
        );
        // It's its own now, so a second change costs no more.
        pool.map(domain, 2, 0x4000_2000, PAGE_SIZE, Attr::UserData).unwrap();
        assert_eq!(pool.free_tables(), free - 1);
    }

    #[test]
    fn freeing_an_owner_gives_back_its_root_and_tables_and_nobody_elses() {
        let mut s = Storage::new(2, 2);
        let mut pool = s.pool();
        let kernel = pool.new_root(1).unwrap();
        pool.map(kernel, 1, 0x4000_0000, PAGE_SIZE, Attr::KernelData).unwrap();
        let domain = pool.clone_root(kernel, 2).unwrap();
        pool.map(domain, 2, 0x4000_1000, PAGE_SIZE, Attr::UserData).unwrap();
        assert_eq!(pool.free_tables(), 0);
        assert!(pool.clone_root(kernel, 3).is_err(), "out of roots");
        pool.free_owner(2);
        assert_eq!(pool.free_tables(), 1);
        assert_eq!(
            pool.translate(kernel, 0x4000_0000),
            Some((0x4000_0000, Attr::KernelData))
        );
        assert!(pool.clone_root(kernel, 3).is_ok());
    }

    #[test]
    fn renaming_moves_everything_an_owner_has() {
        let mut s = Storage::new(1, 1);
        let mut pool = s.pool();
        let root = pool.new_root(9).unwrap();
        pool.map(root, 9, 0x1000, PAGE_SIZE, Attr::KernelData).unwrap();
        pool.rename_owner(9, 4);
        pool.free_owner(9);
        assert_eq!(pool.free_tables(), 0);
        pool.free_owner(4);
        assert_eq!(pool.free_tables(), 1);
        assert_eq!(pool.root_owners[0], FREE);
    }

    #[test]
    fn running_out_of_tables_is_an_error() {
        let mut s = Storage::new(1, 1);
        let mut pool = s.pool();
        let root = pool.new_root(1).unwrap();
        pool.map(root, 1, 0, PAGE_SIZE, Attr::KernelData).unwrap();
        assert_eq!(
            pool.map(root, 1, SECTION_SIZE, PAGE_SIZE, Attr::KernelData),
            Err(OutOfTables)
        );
    }

    #[test]
    fn the_very_top_of_the_address_space_can_be_mapped() {
        let mut s = Storage::new(1, 1);
        let mut pool = s.pool();
        let root = pool.new_root(1).unwrap();
        let top = 0xfff0_0000;
        pool.map(root, 1, top, SECTION_SIZE, Attr::KernelDevice).unwrap();
        assert_eq!(
            pool.translate(root, 0xffff_ffff),
            Some((0xffff_ffff, Attr::KernelDevice))
        );
    }

    /// Random overlapping maps, in two roots, against a page-by-page model.
    #[test]
    fn matches_a_model() {
        let mut rng = 0x1234_5678_u32;
        let mut next = move |limit: u32| {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng % limit
        };
        for _ in 0..50 {
            let mut s = Storage::new(3, 256);
            let mut pool = s.pool();
            let kernel = pool.new_root(1).unwrap();
            let mut model_kernel = BTreeMap::new();
            for _ in 0..8 {
                let start = 0x4000_0000 + next(32 * 256) as usize * PAGE_SIZE;
                let size = (1 + next(600)) as usize * PAGE_SIZE;
                let attr = ALL_ATTRS[next(7) as usize];
                pool.map(kernel, 1, start, size, attr).unwrap();
                for page in (start..start + size).step_by(PAGE_SIZE) {
                    model_kernel.insert(page, attr);
                }
            }
            let domain = pool.clone_root(kernel, 2).unwrap();
            let mut model_domain = model_kernel.clone();
            for _ in 0..8 {
                let start = 0x4000_0000 + next(32 * 256) as usize * PAGE_SIZE;
                let size = (1 + next(600)) as usize * PAGE_SIZE;
                let attr = ALL_ATTRS[next(7) as usize];
                pool.map(domain, 2, start, size, attr).unwrap();
                for page in (start..start + size).step_by(PAGE_SIZE) {
                    model_domain.insert(page, attr);
                }
            }
            for page in (0x3ff0_0000..0x4400_0000).step_by(PAGE_SIZE) {
                let expect = |model: &BTreeMap<usize, Attr>| model.get(&page).map(|a| (page as u64 + 0x10, *a));
                assert_eq!(pool.translate(kernel, page + 0x10), expect(&model_kernel));
                assert_eq!(pool.translate(domain, page + 0x10), expect(&model_domain));
            }
        }
    }

    #[test]
    fn page_entries_fault_until_what_they_track_has_happened() {
        let untouched = Track {
            accessed: false,
            dirty: false,
        };
        let read = Track {
            accessed: true,
            dirty: false,
        };
        let written = Track::USED;
        // Unused: the kind bits say so, whatever else it says.
        assert_eq!(
            ShortPool::page_entry(0x4010_0000, Attr::UserData, untouched) as u32 & 0b11,
            0
        );
        // Read: a page, read-only, though it may be written.
        let entry = ShortPool::page_entry(0x4010_0000, Attr::UserData, read) as u32;
        assert_eq!(entry & 0b10, 0b10);
        assert_eq!(page_fields(entry).access, ACCESS_ALL_READ);
        // Written: as an ordinary page of that kind.
        let entry = ShortPool::page_entry(0x4010_0000, Attr::UserData, written) as u32;
        assert_eq!(page_fields(entry), fields_of(Attr::UserData));
        for track in [untouched, read, written] {
            let entry = ShortPool::page_entry(0x4010_0000, Attr::KernelData, track);
            assert_ne!(entry, 0, "zero is nothing mapped");
            assert_eq!(ShortPool::page_track(entry), track);
            assert_eq!(ShortPool::page_phys(entry), 0x4010_0000);
        }
    }

    #[test]
    fn a_window_of_sections_is_shared_and_says_what_it_writes() {
        let mut storage = Storage::new(3, 8);
        let mut pool = storage.pool();
        let shadow = pool.new_root(7).unwrap();
        let mut none = |_: u64, _: usize| {};
        pool.prepare_window(shadow, 7, 0xc000_0000, 2 * SECTION_SIZE, &mut none)
            .unwrap();
        assert_eq!(pool.free_tables(), 6);
        let real = pool.new_root(1).unwrap();
        pool.share_window(shadow, real, 0xc000_0000, 2 * SECTION_SIZE, &mut none);
        let entry = ShortPool::page_entry(0x4010_0000, Attr::KernelData, Track::USED);
        let mut told = Vec::new();
        let mut sink = |phys: u64, len: usize| told.push((phys, len));
        let wrote = pool.write_page(shadow, 7, 0xc010_3000, entry, &mut sink).unwrap();
        assert_eq!(wrote.old, 0);
        assert_eq!(told, vec![(TABLES_BASE + TABLE_SIZE as u64 + 3 * 4, 4)]);
        assert_eq!(pool.read_page(real, 0xc010_3000), entry);
        assert_eq!(pool.read_page(real, 0xc000_3000), 0);
        let wrote = pool.write_page(shadow, 7, 0xc010_3000, 0, &mut none).unwrap();
        assert_eq!((wrote.old, wrote.freed_table), (entry, false));
        assert_eq!(pool.read_page(real, 0xc010_3000), 0);
    }
}
