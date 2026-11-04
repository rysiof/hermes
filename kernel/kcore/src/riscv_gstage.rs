//! RISC-V's G-stage: the second stage of a guest's translation, from guest-physical addresses to
//! the host's, in the hypervisor extension's Sv39x4.
//!
//! Sv39x4 is Sv39 with two more bits of address at the root: guest-physical addresses are 41 bits,
//! so the root table has 2048 entries, 16 KiB, aligned to 16 KiB. Every leaf has its U bit set, as the
//! G-stage takes every access as a user's, and a leaf without it is a fault for the guest whatever
//! else it says. Leaves here are always 4 KiB pages, and have A and D set, as nothing tracks them.
//!
//! [`GStage::translate`] is the walk the hardware does, in software. The hypervisor uses it to read
//! what a guest's instruction was, and host tests hold the tables to the specification by it; on QEMU
//! the guests' own accesses hold the hardware to the same.

const VALID: u64 = 1 << 0;
const READ: u64 = 1 << 1;
const WRITE: u64 = 1 << 2;
const EXECUTE: u64 = 1 << 3;
const USER: u64 = 1 << 4;
const ACCESSED: u64 = 1 << 6;
const DIRTY: u64 = 1 << 7;
const PPN_SHIFT: u32 = 10;
const PAGE_SHIFT: u32 = 12;
/// The PPN field of an entry: bits 10 to 53.
const PPN_MASK: u64 = ((1 << 44) - 1) << PPN_SHIFT;

pub const PAGE_SIZE: u64 = 1 << PAGE_SHIFT;
/// Guest-physical addresses are this many bits, two more than Sv39's virtual ones.
pub const GPA_BITS: u32 = 41;
pub const ROOT_ENTRIES: usize = 1 << (GPA_BITS - 30);
const ENTRIES: usize = 512;

/// `hgatp`'s mode for Sv39x4.
const HGATP_SV39X4: u64 = 8 << 60;
/// QEMU has 14 bits of VMID on RV64, the most the specification allows.
pub const VMID_BITS: u32 = 14;

/// The root table: four pages, aligned to their size.
#[repr(C, align(16384))]
pub struct Root(pub [u64; ROOT_ENTRIES]);

/// A table at the other two levels.
#[repr(C, align(4096))]
pub struct Table(pub [u64; ENTRIES]);

impl Root {
    pub const fn new() -> Self {
        Self([0; ROOT_ENTRIES])
    }
}

impl Default for Root {
    fn default() -> Self {
        Self::new()
    }
}

impl Table {
    pub const fn new() -> Self {
        Self([0; ENTRIES])
    }
}

impl Default for Table {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Perm {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}

impl Perm {
    pub const R: Self = Self {
        read: true,
        write: false,
        execute: false,
    };
    pub const RW: Self = Self {
        read: true,
        write: true,
        execute: false,
    };
    pub const RX: Self = Self {
        read: true,
        write: false,
        execute: true,
    };
    pub const RWX: Self = Self {
        read: true,
        write: true,
        execute: true,
    };

    fn bits(self) -> u64 {
        (if self.read { READ } else { 0 })
            | (if self.write { WRITE } else { 0 })
            | (if self.execute { EXECUTE } else { 0 })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Fetch,
    Load,
    Store,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    /// Not on a page boundary, or no pages at all.
    Unaligned,
    /// Past what 41 bits can address.
    OutOfRange,
    /// Write without read, which the specification reserves.
    Reserved,
    /// A page there already.
    Overlap,
    /// No table left in the pool for a level that needs one.
    NoTables,
}

/// What the hardware's walk would take a guest-page fault for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestPageFault {
    pub gpa: u64,
    pub access: Access,
}

/// A guest's G-stage tables: a root, and a pool the other levels are taken from. Addresses in entries
/// are the tables' own addresses, which are physical where the kernel's map is the identity, as it is
/// on every RISC-V board here.
pub struct GStage<'a> {
    root: &'a mut Root,
    pool: &'a mut [Table],
    used: usize,
}

fn table_entry(phys: u64) -> u64 {
    (phys >> PAGE_SHIFT) << PPN_SHIFT | VALID
}

fn entry_phys(entry: u64) -> u64 {
    ((entry & PPN_MASK) >> PPN_SHIFT) << PAGE_SHIFT
}

fn is_leaf(entry: u64) -> bool {
    entry & (READ | WRITE | EXECUTE) != 0
}

/// The index into the table at `level`, two being the root.
fn index(gpa: u64, level: u32) -> usize {
    let shift = PAGE_SHIFT + 9 * level;
    let bits = if level == 2 { GPA_BITS - 30 } else { 9 };
    ((gpa >> shift) & ((1 << bits) - 1)) as usize
}

/// What `hgatp` is to be for tables rooted at `root_phys`, for the guest with `vmid`.
pub fn hgatp(root_phys: u64, vmid: u16) -> u64 {
    HGATP_SV39X4 | (u64::from(vmid) & ((1 << VMID_BITS) - 1)) << 44 | root_phys >> PAGE_SHIFT
}

impl<'a> GStage<'a> {
    /// Empties the tables: nothing is mapped.
    pub fn new(root: &'a mut Root, pool: &'a mut [Table]) -> Self {
        root.0.fill(0);
        for table in pool.iter_mut() {
            table.0.fill(0);
        }
        Self { root, pool, used: 0 }
    }

    pub fn root_phys(&self) -> u64 {
        self.root.0.as_ptr() as u64
    }

    fn table_at(&self, phys: u64) -> Option<usize> {
        self.pool[..self.used]
            .iter()
            .position(|table| table.0.as_ptr() as u64 == phys)
    }

    fn entries(&self, table: Option<usize>) -> &[u64] {
        match table {
            None => &self.root.0,
            Some(index) => &self.pool[index].0,
        }
    }

    fn entries_mut(&mut self, table: Option<usize>) -> &mut [u64] {
        match table {
            None => &mut self.root.0,
            Some(index) => &mut self.pool[index].0,
        }
    }

    /// Maps `size` bytes at `gpa` to `hpa`, page by page, with `perm`. Nothing that's mapped already
    /// is changed: overlapping a mapping is an error, after the pages before it are mapped.
    pub fn map(&mut self, gpa: u64, hpa: u64, size: u64, perm: Perm) -> Result<(), MapError> {
        if size == 0 || (gpa | hpa | size) & (PAGE_SIZE - 1) != 0 {
            return Err(MapError::Unaligned);
        }
        if gpa.checked_add(size).is_none_or(|end| end > 1 << GPA_BITS) {
            return Err(MapError::OutOfRange);
        }
        if perm.write && !perm.read {
            return Err(MapError::Reserved);
        }
        for page in (0..size).step_by(PAGE_SIZE as usize) {
            self.map_page(gpa + page, hpa + page, perm)?;
        }
        Ok(())
    }

    fn map_page(&mut self, gpa: u64, hpa: u64, perm: Perm) -> Result<(), MapError> {
        let mut table = None;
        for level in [2, 1] {
            let slot = index(gpa, level);
            let entry = self.entries(table)[slot];
            if entry & VALID == 0 {
                if self.used == self.pool.len() {
                    return Err(MapError::NoTables);
                }
                let next = self.used;
                self.used += 1;
                let phys = self.pool[next].0.as_ptr() as u64;
                self.entries_mut(table)[slot] = table_entry(phys);
                table = Some(next);
            } else if is_leaf(entry) {
                return Err(MapError::Overlap);
            } else {
                table = Some(self.table_at(entry_phys(entry)).ok_or(MapError::Overlap)?);
            }
        }
        let slot = index(gpa, 0);
        let leaf = &mut self.entries_mut(table)[slot];
        if *leaf & VALID != 0 {
            return Err(MapError::Overlap);
        }
        *leaf = (hpa >> PAGE_SHIFT) << PPN_SHIFT | VALID | USER | ACCESSED | DIRTY | perm.bits();
        Ok(())
    }

    /// Where the hardware would take `gpa` to for `access`, or the fault it would take instead.
    pub fn translate(&self, gpa: u64, access: Access) -> Result<u64, GuestPageFault> {
        let fault = GuestPageFault { gpa, access };
        if gpa >> GPA_BITS != 0 {
            return Err(fault);
        }
        let mut table = None;
        for level in [2u32, 1, 0] {
            let entry = self.entries(table)[index(gpa, level)];
            if entry & VALID == 0 || (entry & WRITE != 0 && entry & READ == 0) {
                return Err(fault);
            }
            if is_leaf(entry) {
                let allowed = match access {
                    Access::Fetch => entry & EXECUTE != 0,
                    Access::Load => entry & READ != 0,
                    Access::Store => entry & WRITE != 0,
                };
                let tracked = entry & ACCESSED != 0 && (access != Access::Store || entry & DIRTY != 0);
                if entry & USER == 0 || !allowed || !tracked {
                    return Err(fault);
                }
                let span = PAGE_SHIFT + 9 * level;
                // A superpage's address has to be aligned to its size.
                if entry_phys(entry) & ((1 << span) - 1) != 0 {
                    return Err(fault);
                }
                return Ok(entry_phys(entry) | (gpa & ((1 << span) - 1)));
            }
            if level == 0 {
                return Err(fault);
            }
            table = Some(self.table_at(entry_phys(entry)).ok_or(fault)?);
        }
        Err(fault)
    }
}

/// Host memory as guests have been given it, so that no two guests are given the same bytes: a
/// partition that one VM's tables could reach into another's isn't one.
pub struct Claims<const N: usize> {
    claims: [(u16, u64, u64); N],
    count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimError {
    /// Some of it is another guest's, which is named.
    Overlaps(u16),
    Full,
}

impl<const N: usize> Claims<N> {
    pub const fn new() -> Self {
        Self {
            claims: [(0, 0, 0); N],
            count: 0,
        }
    }

    /// Gives `size` bytes of host memory at `start` to `vm`. A guest may have the same bytes twice, at
    /// two guest-physical addresses, but no other guest may have them.
    pub fn claim(&mut self, vm: u16, start: u64, size: u64) -> Result<(), ClaimError> {
        let end = start.saturating_add(size);
        for &(owner, other_start, other_end) in &self.claims[..self.count] {
            if owner != vm && start < other_end && other_start < end {
                return Err(ClaimError::Overlaps(owner));
            }
        }
        if self.count == N {
            return Err(ClaimError::Full);
        }
        self.claims[self.count] = (vm, start, end);
        self.count += 1;
        Ok(())
    }

    /// Gives back everything `vm` had.
    pub fn release(&mut self, vm: u16) {
        let mut kept = 0;
        for index in 0..self.count {
            if self.claims[index].0 != vm {
                self.claims[kept] = self.claims[index];
                kept += 1;
            }
        }
        self.count = kept;
    }
}

impl<const N: usize> Default for Claims<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::boxed::Box;
    use std::vec::Vec;

    fn tables(pool: usize) -> (Box<Root>, Vec<Table>) {
        (Box::new(Root::new()), (0..pool).map(|_| Table::new()).collect())
    }

    #[test]
    fn a_page_goes_where_it_was_mapped_with_its_offset() {
        let (mut root, mut pool) = tables(4);
        let mut g = GStage::new(&mut root, &mut pool);
        g.map(0x8000_0000, 0x9020_0000, 0x2000, Perm::RW).unwrap();
        assert_eq!(g.translate(0x8000_0123, Access::Load), Ok(0x9020_0123));
        assert_eq!(g.translate(0x8000_1ff8, Access::Store), Ok(0x9020_1ff8));
        assert!(g.translate(0x8000_2000, Access::Load).is_err());
        assert!(g.translate(0x7fff_fff8, Access::Load).is_err());
    }

    #[test]
    fn each_access_needs_its_own_permission() {
        let (mut root, mut pool) = tables(4);
        let mut g = GStage::new(&mut root, &mut pool);
        g.map(0x8000_0000, 0x9000_0000, 0x1000, Perm::RX).unwrap();
        g.map(0x8000_1000, 0x9000_1000, 0x1000, Perm::RW).unwrap();
        g.map(0x8000_2000, 0x9000_2000, 0x1000, Perm::R).unwrap();
        assert!(g.translate(0x8000_0000, Access::Fetch).is_ok());
        assert!(g.translate(0x8000_0000, Access::Load).is_ok());
        assert_eq!(
            g.translate(0x8000_0000, Access::Store),
            Err(GuestPageFault {
                gpa: 0x8000_0000,
                access: Access::Store
            })
        );
        assert!(g.translate(0x8000_1000, Access::Store).is_ok());
        assert!(g.translate(0x8000_1000, Access::Fetch).is_err());
        assert!(g.translate(0x8000_2000, Access::Load).is_ok());
        assert!(g.translate(0x8000_2000, Access::Store).is_err());
        assert!(g.translate(0x8000_2000, Access::Fetch).is_err());
    }

    #[test]
    fn every_leaf_is_a_users_and_tracked() {
        let (mut root, mut pool) = tables(4);
        let mut g = GStage::new(&mut root, &mut pool);
        g.map(0x1000, 0x5000, 0x1000, Perm::RWX).unwrap();
        let leaf = g.pool[1].0[1];
        assert_eq!(
            leaf & (USER | ACCESSED | DIRTY | VALID),
            USER | ACCESSED | DIRTY | VALID
        );
        assert_eq!(entry_phys(leaf), 0x5000);
        // And the walk refuses a leaf that isn't, as the hardware does.
        g.pool[1].0[1] = leaf & !USER;
        assert!(g.translate(0x1000, Access::Load).is_err());
        g.pool[1].0[1] = leaf & !DIRTY;
        assert!(g.translate(0x1000, Access::Load).is_ok());
        assert!(g.translate(0x1000, Access::Store).is_err());
    }

    #[test]
    fn the_root_has_two_more_bits_than_sv39() {
        let (mut root, mut pool) = tables(8);
        let mut g = GStage::new(&mut root, &mut pool);
        // 41 bits: the top gigabyte of the 2 TiB, at the root's last entry.
        let top = (1u64 << GPA_BITS) - 0x4000_0000;
        g.map(top, 0x9000_0000, 0x1000, Perm::RW).unwrap();
        assert_ne!(g.root.0[ROOT_ENTRIES - 1], 0);
        assert_eq!(g.translate(top + 8, Access::Load), Ok(0x9000_0008));
        // An address with the 39th or 40th bit set isn't the same as one without.
        assert!(g.translate(top & ((1 << 39) - 1), Access::Load).is_err());
        assert_eq!(
            g.map(1 << GPA_BITS, 0x9000_0000, 0x1000, Perm::RW),
            Err(MapError::OutOfRange)
        );
        assert!(g.translate(1 << GPA_BITS, Access::Load).is_err());
    }

    #[test]
    fn mappings_never_overlap() {
        let (mut root, mut pool) = tables(4);
        let mut g = GStage::new(&mut root, &mut pool);
        g.map(0x8000_0000, 0x9000_0000, 0x3000, Perm::RW).unwrap();
        assert_eq!(
            g.map(0x8000_2000, 0xa000_0000, 0x1000, Perm::RW),
            Err(MapError::Overlap)
        );
        assert_eq!(g.translate(0x8000_2000, Access::Load), Ok(0x9000_2000));
    }

    #[test]
    fn what_cant_be_mapped_isnt() {
        let (mut root, mut pool) = tables(2);
        let mut g = GStage::new(&mut root, &mut pool);
        assert_eq!(
            g.map(0x8000_0800, 0x9000_0000, 0x1000, Perm::RW),
            Err(MapError::Unaligned)
        );
        assert_eq!(g.map(0x8000_0000, 0x9000_0000, 0, Perm::RW), Err(MapError::Unaligned));
        let write_only = Perm {
            read: false,
            write: true,
            execute: false,
        };
        assert_eq!(
            g.map(0x8000_0000, 0x9000_0000, 0x1000, write_only),
            Err(MapError::Reserved)
        );
        g.map(0x8000_0000, 0x9000_0000, 0x1000, Perm::RW).unwrap();
        // Another 2 MiB needs a third table.
        assert_eq!(
            g.map(0x8020_0000, 0x9000_0000, 0x1000, Perm::RW),
            Err(MapError::NoTables)
        );
    }

    #[test]
    fn hgatp_is_sv39x4_with_the_vmid() {
        assert_eq!(hgatp(0x8040_4000, 3), 8 << 60 | 3 << 44 | 0x80404);
        assert_eq!(hgatp(0x8040_4000, 0xffff) >> 44 & 0xffff, 0x3fff);
    }

    #[test]
    fn no_two_guests_have_the_same_bytes() {
        let mut claims = Claims::<4>::new();
        claims.claim(1, 0x9000_0000, 0x10000).unwrap();
        claims.claim(1, 0x9000_8000, 0x1000).unwrap();
        assert_eq!(claims.claim(2, 0x9000_f000, 0x2000), Err(ClaimError::Overlaps(1)));
        assert_eq!(claims.claim(2, 0x8fff_f000, 0x2000), Err(ClaimError::Overlaps(1)));
        claims.claim(2, 0x9001_0000, 0x1000).unwrap();
        claims.release(1);
        claims.claim(2, 0x9000_0000, 0x1000).unwrap();
    }
}
