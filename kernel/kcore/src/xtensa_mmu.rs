//! Xtensa's MMU (version 3, as on the dc233c), as a [`crate::pagetable::Format`]: Zephyr's two levels,
//! an L1 table of 1024 entries of 4 MiB and L2 tables of 1024 entries of 4 KiB, each entry 32 bits.
//!
//! The hardware reads only L2 entries, and those through virtual addresses: a miss in the TLB loads the
//! entry at `PTEVADDR + (vaddr >> 10)`, which is found only if the TLB already maps that page of
//! L2 tables. That's what the L1 table is for. Its entry for a region is an L2 entry too, one that maps
//! the region's page of the PTEVADDR window to its L2 table, and the port keeps the L1 table itself
//! mapped where the window would show it, so the miss that a missing L2 page causes is resolved by
//! loading from it once. See `arch/xtensa/src/port.s` and §7.59 of the design.
//!
//! An entry is the physical page in bits 31 to 12, the ring in bits 5 and 4, and the attribute in bits
//! 3 to 0: readable below 12, with bit 0 for executable and bit 1 for writable, bits 3 and 2 the cache
//! mode, 0 being bypass. 12, 14 and 15 are no access at all. Bits 11 to 6 are the hardware's to ignore,
//! and here say what was asked for, whatever the hardware is being shown at the moment.
//!
//! Zero is something here: a kernel page of physical page 0, readable. So what the hardware is given
//! is what the [`Format`] works in with the ring's bits and the attribute's bits 3 and 2 flipped, which
//! makes nothing at all, to the generic code, ring 3 and attribute 12 to the hardware: no access, and
//! for user mode too a fault that says whether it was a write, which a ring below its own wouldn't.
//! Every table starts as that.

use crate::pagetable::{Attr, Format, Table, Track};

/// What's flipped between the generic code's entries and the hardware's: ring 3, no access.
pub const FLIP: u64 = USER_RING << RING_SHIFT | ATTR_ILLEGAL as u64;
/// The hardware's attribute for no access at all.
pub const ATTR_ILLEGAL: u32 = 12;
const ATTR_EXECUTE: u64 = 1 << 0;
const ATTR_WRITE: u64 = 1 << 1;
const ATTR_MASK: u64 = 0xf;
const RING_SHIFT: u32 = 4;
/// The ring of a user page: what user mode runs in. Ring 0 is the kernel's.
pub const USER_RING: u64 = 3;
const RING_MASK: u64 = 3 << RING_SHIFT;
/// Bits for software, which say what was asked for.
const SW_WRITE: u64 = 1 << 6;
const SW_EXECUTE: u64 = 1 << 7;
const SW_USER: u64 = 1 << 8;
const SW_DEVICE: u64 = 1 << 9;
const SW_ACCESSED: u64 = 1 << 10;
const SW_DIRTY: u64 = 1 << 11;
const PAGE: u64 = 0xffff_f000;

/// A word of two entries, each no access, as every table starts.
const EMPTY_WORD: u64 = FLIP << 32 | FLIP;

fn sw_bits(attr: Attr) -> u64 {
    match attr {
        Attr::KernelCode => SW_EXECUTE,
        Attr::KernelReadOnly => 0,
        Attr::KernelData => SW_WRITE,
        Attr::KernelDevice => SW_WRITE | SW_DEVICE,
        Attr::UserCode => SW_USER | SW_EXECUTE,
        Attr::UserReadOnly => SW_USER,
        Attr::UserData => SW_USER | SW_WRITE,
    }
}

fn attr_from(entry: u64) -> Attr {
    match (entry & SW_USER != 0, entry & SW_WRITE != 0, entry & SW_EXECUTE != 0) {
        (true, true, _) => Attr::UserData,
        (true, false, true) => Attr::UserCode,
        (true, false, false) => Attr::UserReadOnly,
        (false, true, _) if entry & SW_DEVICE != 0 => Attr::KernelDevice,
        (false, true, _) => Attr::KernelData,
        (false, false, true) => Attr::KernelCode,
        (false, false, false) => Attr::KernelReadOnly,
    }
}

/// The hardware's entry, from what was asked for: a user page in the user's ring, nothing
/// at all until it's been used, and not writable until it's been written. The cache is bypassed,
/// as it was with the MMU at reset, which keeps the tables seen as they're written.
pub fn hardware_entry(phys: u64, sw: u64) -> u64 {
    let ring = if sw & SW_USER != 0 { USER_RING } else { 0 };
    let attr = if sw & SW_ACCESSED == 0 {
        ATTR_ILLEGAL as u64
    } else {
        let execute = if sw & SW_EXECUTE != 0 { ATTR_EXECUTE } else { 0 };
        let write = if sw & SW_WRITE != 0 && sw & SW_DIRTY != 0 {
            ATTR_WRITE
        } else {
            0
        };
        execute | write
    };
    (phys & PAGE) | sw | ring << RING_SHIFT | attr
}

/// What the generic code is handed for a hardware entry, and the other way round.
const fn flip(entry: u64) -> u64 {
    entry ^ FLIP
}

/// An L1 entry for an L2 table: the page of the PTEVADDR window that shows it, for the kernel's ring,
/// readable. The hardware reads it, through the window, only as data.
pub const fn l1_hardware_entry(table: u64) -> u64 {
    table & PAGE
}

/// Two levels: 4 MiB and 4 KiB. Only the L2 entries are leaves; an L1 entry is always a table.
pub struct XtensaMmu;

impl Format for XtensaMmu {
    const LEVELS: usize = 2;
    const FIRST_BLOCK_LEVEL: usize = 1;
    const ENTRIES: usize = 1024;

    fn shift(level: usize) -> u32 {
        22 - 10 * level as u32
    }

    fn get(table: &Table, index: usize) -> u64 {
        flip(table.0[index / 2] >> (index % 2 * 32) & 0xffff_ffff)
    }

    fn set(table: &mut Table, index: usize, entry: u64) {
        let shift = index % 2 * 32;
        let word = &mut table.0[index / 2];
        *word = *word & !(0xffff_ffffu64 << shift) | (flip(entry) & 0xffff_ffff) << shift;
    }

    fn entry_size() -> usize {
        size_of::<u32>()
    }

    fn clear_table(table: &mut Table) {
        table.0.fill(EMPTY_WORD);
    }

    fn table_entry(phys: u64) -> u64 {
        flip(l1_hardware_entry(phys))
    }

    fn leaf_entry(phys: u64, _level: usize, attr: Attr) -> u64 {
        flip(hardware_entry(phys, sw_bits(attr) | SW_ACCESSED | SW_DIRTY))
    }

    fn is_table(entry: u64, level: usize) -> bool {
        level == 0 && entry != 0
    }

    fn is_present(entry: u64) -> bool {
        entry != 0
    }

    fn table_phys(entry: u64) -> u64 {
        entry & PAGE
    }

    fn split_entry(_entry: u64, _level: usize, _index: usize) -> u64 {
        unreachable!("there are no blocks to split: an L1 entry is always a table")
    }

    fn decode_leaf(entry: u64, _level: usize) -> (u64, Attr) {
        (entry & PAGE, attr_from(flip(entry)))
    }

    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64 {
        let accessed = if track.accessed { SW_ACCESSED } else { 0 };
        let dirty = if track.dirty { SW_DIRTY } else { 0 };
        flip(hardware_entry(phys, sw_bits(attr) | accessed | dirty))
    }

    /// The hardware notes neither, so it's what was last set: the fault on the access that would have
    /// changed it is what lets software set it.
    fn page_track(entry: u64) -> Track {
        let entry = flip(entry);
        Track {
            accessed: entry & SW_ACCESSED != 0,
            dirty: entry & SW_DIRTY != 0,
        }
    }

    fn page_phys(entry: u64) -> u64 {
        entry & PAGE
    }
}

/// The ring and attribute the hardware sees in an entry as the generic code has it.
pub fn hardware_ring_attr(entry: u64) -> (u64, u64) {
    let hw = flip(entry);
    ((hw & RING_MASK) >> RING_SHIFT, hw & ATTR_MASK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pagetable::tests::window_against_model;
    use crate::pagetable::{FREE, PAGE_SIZE, Pool};
    use std::vec;
    use std::vec::Vec;

    /// What the CPU does for an access, as QEMU's `get_physical_addr_mmu` has it, with every page
    /// of L2 tables reachable through the window: the cause it takes, if any.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Fault {
        /// EXCCAUSE 26 or 18: the page's ring is below the one running.
        Privilege,
        /// 28, 29 or 20: the attribute doesn't allow it.
        Prohibited,
    }

    const BASE: u64 = 0x0040_0000;

    /// The raw word the hardware loads for `va`, from the L2 table that the root's L1 entry says,
    /// both read as memory, without any `Format` method.
    fn hardware_pte(tables: &[Table], root_phys: u64, va: u64) -> u32 {
        let raw = |table_phys: u64, index: usize| {
            let table = &tables[((table_phys - BASE) / PAGE_SIZE as u64) as usize];
            (table.0[index / 2] >> (index % 2 * 32)) as u32
        };
        let l1 = raw(root_phys, (va >> 22) as usize);
        assert!(l1 & 0xf < 12, "every L1 entry the window reaches is readable");
        assert_eq!(l1 >> 4 & 3, 0, "the window is the kernel's");
        raw(u64::from(l1 & 0xffff_f000), (va >> 12) as usize & 1023)
    }

    fn access(tables: &[Table], root_phys: u64, va: u64, ring: u32, write: bool, execute: bool) -> Result<u64, Fault> {
        let pte = hardware_pte(tables, root_phys, va);
        if (pte >> 4 & 3) < ring {
            return Err(Fault::Privilege);
        }
        let attr = pte & 0xf;
        if attr >= 12 || (write && attr & 2 == 0) || (execute && attr & 1 == 0) {
            return Err(Fault::Prohibited);
        }
        Ok(u64::from(pte & 0xffff_f000) + (va & 0xfff))
    }

    fn fixture(count: usize) -> (Vec<Table>, Vec<u16>) {
        (vec![Table::empty(); count], vec![FREE; count])
    }

    #[test]
    fn an_empty_table_is_no_access_to_the_hardware() {
        let mut table = Table::empty();
        XtensaMmu::clear_table(&mut table);
        for index in 0..1024 {
            assert_eq!(XtensaMmu::get(&table, index), 0);
            assert_eq!((table.0[index / 2] >> (index % 2 * 32)) as u32 & 0xf, ATTR_ILLEGAL);
        }
    }

    #[test]
    fn entries_are_32_bits_side_by_side() {
        let mut table = Table::empty();
        XtensaMmu::clear_table(&mut table);
        XtensaMmu::set(&mut table, 3, 0x1234_5671);
        assert_eq!(table.0[1], (0x1234_5671 ^ FLIP) << 32 | FLIP);
        assert_eq!(XtensaMmu::get(&table, 3), 0x1234_5671);
        XtensaMmu::set(&mut table, 3, 0);
        assert_eq!(table.0[1], EMPTY_WORD);
    }

    #[test]
    fn kernel_and_user_pages_are_held_to_their_rings_and_attributes() {
        let (mut tables, mut owners) = fixture(8);
        let mut pool = Pool::<XtensaMmu>::new(&mut tables, &mut owners, BASE);
        let root = pool.new_root(1).unwrap();
        let root_phys = pool.phys(root);
        let ram = 0x0010_0000usize;
        pool.map(root, 1, ram, 8 << 20, Attr::KernelData).unwrap();
        pool.map(root, 1, ram, 0x1000, Attr::KernelCode).unwrap();
        pool.map(root, 1, ram + 0x1000, 0x1000, Attr::KernelReadOnly).unwrap();
        let user = pool.clone_root(root, 2).unwrap();
        let user_phys = pool.phys(user);
        pool.map(user, 2, ram + 0x2000, 0x1000, Attr::UserData).unwrap();
        pool.map(user, 2, ram, 0x1000, Attr::UserCode).unwrap();
        pool.map(user, 2, ram + 0x3000, 0x1000, Attr::UserReadOnly).unwrap();
        drop(pool);
        let ram = ram as u64;
        let kernel = |va, write, execute| access(&tables, root_phys, va, 0, write, execute);
        let ring3 = |va, write, execute| access(&tables, user_phys, va, 3, write, execute);
        // The kernel's code runs and can't be written; its read-only data can't be run or written; its
        // data can't be run.
        assert_eq!(kernel(ram + 0x10, false, true), Ok(ram + 0x10));
        assert_eq!(kernel(ram + 0x10, true, false), Err(Fault::Prohibited));
        assert_eq!(kernel(ram + 0x1010, false, false), Ok(ram + 0x1010));
        assert_eq!(kernel(ram + 0x1010, true, false), Err(Fault::Prohibited));
        assert_eq!(kernel(ram + 0x1010, false, true), Err(Fault::Prohibited));
        assert_eq!(kernel(ram + 0x5000, true, false), Ok(ram + 0x5000));
        assert_eq!(kernel(ram + 0x5000, false, true), Err(Fault::Prohibited));
        // Nothing below RAM, so not page 0 either, and nothing past it.
        assert_eq!(kernel(0, false, false), Err(Fault::Prohibited));
        assert_eq!(kernel(ram + (8 << 20), false, false), Err(Fault::Prohibited));
        // Ring 3 has only what the domain gives it, and the kernel all of that too.
        assert_eq!(ring3(ram + 0x5000, false, false), Err(Fault::Privilege));
        assert_eq!(ring3(ram + 0x2010, true, false), Ok(ram + 0x2010));
        assert_eq!(ring3(ram + 0x2010, false, true), Err(Fault::Prohibited));
        assert_eq!(ring3(ram + 0x10, false, true), Ok(ram + 0x10));
        assert_eq!(ring3(ram + 0x10, true, false), Err(Fault::Prohibited));
        assert_eq!(ring3(ram + 0x3010, true, false), Err(Fault::Prohibited));
        assert_eq!(
            access(&tables, user_phys, ram + 0x2010, 0, true, false),
            Ok(ram + 0x2010)
        );
        // The domain's copy didn't touch the kernel's map.
        assert_eq!(
            access(&tables, root_phys, ram + 0x2010, 3, false, false),
            Err(Fault::Privilege)
        );
    }

    #[test]
    fn pages_fault_until_what_they_track_has_happened() {
        let fresh = Track {
            accessed: false,
            dirty: false,
        };
        let read = Track {
            accessed: true,
            dirty: false,
        };
        for (track, reads, writes) in [
            (fresh, Err(Fault::Prohibited), Err(Fault::Prohibited)),
            (read, Ok(0x0020_0000), Err(Fault::Prohibited)),
            (Track::USED, Ok(0x0020_0000), Ok(0x0020_0000)),
        ] {
            let entry = XtensaMmu::page_entry(0x0020_0000, Attr::UserData, track);
            assert_ne!(entry, 0);
            assert_eq!(XtensaMmu::page_track(entry), track);
            assert_eq!(XtensaMmu::page_phys(entry), 0x0020_0000);
            let (mut tables, mut owners) = fixture(4);
            let mut pool = Pool::<XtensaMmu>::new(&mut tables, &mut owners, BASE);
            let root = pool.new_root(1).unwrap();
            let root_phys = pool.phys(root);
            pool.write_page(root, 1, 0xc000_0000, entry, &mut |_: u64, _: usize| {})
                .unwrap();
            drop(pool);
            assert_eq!(access(&tables, root_phys, 0xc000_0000, 3, false, false), reads);
            assert_eq!(access(&tables, root_phys, 0xc000_0000, 3, true, false), writes);
        }
    }

    #[test]
    fn what_was_asked_for_reads_back() {
        for attr in [
            Attr::KernelCode,
            Attr::KernelReadOnly,
            Attr::KernelData,
            Attr::KernelDevice,
            Attr::UserCode,
            Attr::UserReadOnly,
            Attr::UserData,
        ] {
            let entry = XtensaMmu::leaf_entry(0x0123_4000, 1, attr);
            assert_eq!(XtensaMmu::decode_leaf(entry, 1), (0x0123_4000, attr));
        }
    }

    #[test]
    fn random_windows_match_a_model() {
        window_against_model::<XtensaMmu>(0x4000_0000, 4096, 0xcccc);
    }
}
