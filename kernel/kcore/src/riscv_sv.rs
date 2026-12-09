//! RISC-V page table entries: Sv39, or Sv48 with a fourth level above it, on RV64, and Sv32 on RV32, as
//! [`crate::pagetable::Format`]s. Sv48's entries are Sv39's, so all that differs is the level count and
//! `satp`'s mode.
//!
//! Sv32's tables are a page like all the others, but of 1024 32-bit entries, which is what the
//! `Format` methods for reaching an entry are for.
//!
//! A page's accessed and dirty bits are in its entry. Whether the hardware sets those by itself or
//! faults so that software can is up to the implementation (Svadu, or Svade), so an unused page has
//! them clear and either works: the handler for the fault sets them, as for any other format.

use crate::pagetable::{Attr, Format, Table, Track, shift_of};

const VALID: u64 = 1 << 0;
const READ: u64 = 1 << 1;
const WRITE: u64 = 1 << 2;
const EXECUTE: u64 = 1 << 3;
const USER: u64 = 1 << 4;
const ACCESSED: u64 = 1 << 6;
const DIRTY: u64 = 1 << 7;
/// A bit for software. Without Svpbmt it's the addresses of devices that make them devices, so this
/// is only what lets `decode_leaf` say what was asked for.
const SOFT_DEVICE: u64 = 1 << 8;
const FLAGS: u64 = 0x3ff;
const PPN_SHIFT: u32 = 10;
const PAGE_SHIFT: u32 = 12;

fn attr_bits(attr: Attr) -> u64 {
    match attr {
        Attr::KernelCode => READ | EXECUTE,
        Attr::KernelReadOnly => READ,
        Attr::KernelData => READ | WRITE,
        Attr::KernelDevice => READ | WRITE | SOFT_DEVICE,
        Attr::UserCode => READ | EXECUTE | USER,
        Attr::UserReadOnly => READ | USER,
        Attr::UserData => READ | WRITE | USER,
    }
}

fn attr_from(entry: u64) -> Attr {
    match (entry & USER != 0, entry & WRITE != 0, entry & EXECUTE != 0) {
        (true, true, _) => Attr::UserData,
        (true, false, true) => Attr::UserCode,
        (true, false, false) => Attr::UserReadOnly,
        (false, true, _) if entry & SOFT_DEVICE != 0 => Attr::KernelDevice,
        (false, true, _) => Attr::KernelData,
        (false, false, true) => Attr::KernelCode,
        (false, false, false) => Attr::KernelReadOnly,
    }
}

fn to_entry(phys: u64) -> u64 {
    (phys >> PAGE_SHIFT) << PPN_SHIFT
}

fn to_phys(entry: u64) -> u64 {
    (entry >> PPN_SHIFT) << PAGE_SHIFT
}

fn split(entry: u64, child_shift: u32, index: usize) -> u64 {
    (entry & FLAGS) | to_entry(to_phys(entry) + ((index as u64) << child_shift))
}

macro_rules! common {
    () => {
        fn table_entry(phys: u64) -> u64 {
            to_entry(phys) | VALID
        }

        /// With both bits set, as nothing in these maps tracks them, and on hardware that faults
        /// otherwise that's how to not take those faults.
        fn leaf_entry(phys: u64, _level: usize, attr: Attr) -> u64 {
            to_entry(phys) | VALID | ACCESSED | DIRTY | attr_bits(attr)
        }

        fn is_table(entry: u64, _level: usize) -> bool {
            entry & VALID != 0 && entry & (READ | WRITE | EXECUTE) == 0
        }

        fn is_present(entry: u64) -> bool {
            entry & VALID != 0
        }

        fn table_phys(entry: u64) -> u64 {
            to_phys(entry)
        }

        fn split_entry(entry: u64, level: usize, index: usize) -> u64 {
            split(entry, Self::shift(level + 1), index)
        }

        fn decode_leaf(entry: u64, _level: usize) -> (u64, Attr) {
            (to_phys(entry), attr_from(entry))
        }

        fn page_entry(phys: u64, attr: Attr, track: Track) -> u64 {
            let accessed = if track.accessed { ACCESSED } else { 0 };
            let dirty = if track.dirty { DIRTY } else { 0 };
            to_entry(phys) | VALID | attr_bits(attr) | accessed | dirty
        }

        fn page_track(entry: u64) -> Track {
            Track {
                accessed: entry & ACCESSED != 0,
                dirty: entry & DIRTY != 0,
            }
        }

        fn page_phys(entry: u64) -> u64 {
            to_phys(entry)
        }
    };
}

/// Three levels: 1 GiB, 2 MiB and 4 KiB.
pub struct Sv39;

impl Format for Sv39 {
    const LEVELS: usize = 3;
    const FIRST_BLOCK_LEVEL: usize = 1;

    common!();
}

/// Four levels: 512 GiB, then Sv39's three, with leaves from 2 MiB down as Sv39's are.
pub struct Sv48;

impl Format for Sv48 {
    const LEVELS: usize = 4;
    const FIRST_BLOCK_LEVEL: usize = 2;

    common!();
}

/// Two levels: 4 MiB and 4 KiB.
pub struct Sv32;

impl Format for Sv32 {
    const LEVELS: usize = 2;
    const FIRST_BLOCK_LEVEL: usize = 0;
    const ENTRIES: usize = 1024;

    fn shift(level: usize) -> u32 {
        22 - 10 * level as u32
    }

    fn get(table: &Table, index: usize) -> u64 {
        table.0[index / 2] >> (index % 2 * 32) & 0xffff_ffff
    }

    fn set(table: &mut Table, index: usize, entry: u64) {
        let shift = index % 2 * 32;
        let word = &mut table.0[index / 2];
        *word = *word & !(0xffff_ffffu64 << shift) | (entry & 0xffff_ffff) << shift;
    }

    fn entry_size() -> usize {
        size_of::<u32>()
    }

    common!();
}

/// `satp` for a root, in the form each of them wants, no ASID.
pub const fn satp_sv39(root: u64) -> u64 {
    8 << 60 | root >> PAGE_SHIFT
}

pub const fn satp_sv48(root: u64) -> u64 {
    9 << 60 | root >> PAGE_SHIFT
}

/// The mode a `satp` value asks for, which reads back as 0, Bare, if the hart doesn't have it: writing
/// an unsupported mode leaves `satp` as it was.
pub const fn satp_mode(satp: u64) -> u64 {
    satp >> 60
}

pub const fn satp_sv32(root: u64) -> u32 {
    1 << 31 | (root >> PAGE_SHIFT) as u32
}

const _: () = assert!(shift_of(3, 0) == 30);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pagetable::tests::window_against_model;
    use crate::pagetable::{FREE, PAGE_SIZE, Pool, Table};
    use std::vec;
    use std::vec::Vec;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Fault {
        Translation,
        Permission,
        /// A or D isn't set, on hardware that wants that done for it.
        Tracking,
    }

    /// Walks tables as the privileged spec says hardware does, from the bits alone.
    fn walk<F: Format>(
        tables: &[Table],
        root_phys: u64,
        va: u64,
        user: bool,
        write: bool,
        execute: bool,
    ) -> Result<u64, Fault> {
        let mut table = root_phys;
        for level in 0..F::LEVELS {
            let shift = F::shift(level);
            let index = (va >> shift) as usize & (F::ENTRIES - 1);
            let entry = F::get(&tables[((table - BASE) / PAGE_SIZE as u64) as usize], index);
            if entry & VALID == 0 {
                return Err(Fault::Translation);
            }
            if entry & (READ | WRITE | EXECUTE) == 0 {
                table = to_phys(entry);
                continue;
            }
            // W without R is reserved.
            assert!(entry & READ != 0 || entry & WRITE == 0, "reserved permissions");
            let offset = va & ((1 << shift) - 1);
            assert_eq!(to_phys(entry) & ((1 << shift) - 1), 0, "a misaligned superpage");
            let allowed = if execute {
                entry & EXECUTE != 0 && (entry & USER != 0) == user
            } else if write {
                entry & WRITE != 0
            } else {
                entry & READ != 0
            };
            if !allowed || (user && entry & USER == 0) {
                return Err(Fault::Permission);
            }
            if entry & ACCESSED == 0 || (write && entry & DIRTY == 0) {
                return Err(Fault::Tracking);
            }
            return Ok(to_phys(entry) + offset);
        }
        Err(Fault::Translation)
    }

    const BASE: u64 = 0x8040_0000;

    fn fixture(count: usize) -> (Vec<Table>, Vec<u16>) {
        (vec![Table::empty(); count], vec![FREE; count])
    }

    #[test]
    fn random_windows_match_a_model() {
        window_against_model::<Sv39>(0x20_0000_0000, 4096, 0xaaaa);
        window_against_model::<Sv48>(0x20_0000_0000, 4096, 0xcccc);
        window_against_model::<Sv32>(0xc000_0000, 4096, 0xbbbb);
    }

    fn checks_identity_maps<F: Format>(ram: usize, mib: usize) {
        let (mut tables, mut owners) = fixture(16);
        let mut pool = Pool::<F>::new(&mut tables, &mut owners, BASE);
        let root = pool.new_root(1).unwrap();
        let root_phys = pool.phys(root);
        pool.map(root, 1, ram, mib << 20, Attr::KernelData).unwrap();
        pool.map(root, 1, ram + 0x20_0000, 0x1000, Attr::KernelCode).unwrap();
        pool.map(root, 1, ram + 0x20_1000, 0x1000, Attr::UserData).unwrap();
        drop(pool);
        let go = |va: u64, user, write, execute| walk::<F>(&tables, root_phys, va, user, write, execute);
        let ram = ram as u64;
        assert_eq!(go(ram + 0x1234, false, true, false), Ok(ram + 0x1234));
        assert_eq!(go(ram + 0x1234, true, false, false), Err(Fault::Permission));
        assert_eq!(go(ram + 0x1234, false, false, true), Err(Fault::Permission));
        // Splitting a superpage kept the rest of it where it was.
        assert_eq!(go(ram + 0x20_2008, false, true, false), Ok(ram + 0x20_2008));
        assert_eq!(go(ram + 0x20_0010, false, false, true), Ok(ram + 0x20_0010));
        assert_eq!(go(ram + 0x20_0010, false, true, false), Err(Fault::Permission));
        assert_eq!(go(ram + 0x20_1010, true, true, false), Ok(ram + 0x20_1010));
        assert_eq!(
            go(ram + ((mib as u64) << 20), false, false, false),
            Err(Fault::Translation)
        );
    }

    #[test]
    fn identity_maps_walk_as_the_spec_says() {
        checks_identity_maps::<Sv39>(0x8000_0000, 64);
        checks_identity_maps::<Sv48>(0x8000_0000, 64);
        checks_identity_maps::<Sv32>(0x8000_0000, 64);
    }

    #[test]
    fn sv32_entries_are_32_bits_side_by_side() {
        let mut table = Table::empty();
        Sv32::set(&mut table, 3, 0x1234_5671);
        Sv32::set(&mut table, 2, 0xffff_ffff);
        assert_eq!(table.0[1], 0x1234_5671_ffff_ffff);
        assert_eq!(Sv32::get(&table, 3), 0x1234_5671);
        Sv32::set(&mut table, 3, 0);
        assert_eq!(table.0[1], 0xffff_ffff);
    }

    fn untracked_fault_then_work<F: Format>() {
        let attr = Attr::UserData;
        let fresh = F::page_entry(
            0x8020_0000,
            attr,
            Track {
                accessed: false,
                dirty: false,
            },
        );
        let read = F::page_entry(
            0x8020_0000,
            attr,
            Track {
                accessed: true,
                dirty: false,
            },
        );
        let written = F::page_entry(0x8020_0000, attr, Track::USED);
        for (entry, reads, writes) in [
            (fresh, Err(Fault::Tracking), Err(Fault::Tracking)),
            (read, Ok(0x8020_0000), Err(Fault::Tracking)),
            (written, Ok(0x8020_0000), Ok(0x8020_0000)),
        ] {
            let (mut tables, mut owners) = fixture(4);
            let mut pool = Pool::<F>::new(&mut tables, &mut owners, BASE);
            let root = pool.new_root(1).unwrap();
            let root_phys = pool.phys(root);
            pool.write_page(root, 1, 0xc000_0000, entry, &mut |_: u64, _: usize| {})
                .unwrap();
            drop(pool);
            assert_eq!(walk::<F>(&tables, root_phys, 0xc000_0000, true, false, false), reads);
            assert_eq!(walk::<F>(&tables, root_phys, 0xc000_0000, true, true, false), writes);
        }
    }

    #[test]
    fn page_entries_fault_until_what_they_track_has_happened() {
        untracked_fault_then_work::<Sv39>();
        untracked_fault_then_work::<Sv48>();
        untracked_fault_then_work::<Sv32>();
    }

    #[test]
    fn satp_says_the_mode_and_the_root() {
        assert_eq!(satp_sv39(0x8040_0000), 8 << 60 | 0x80400);
        assert_eq!(satp_sv48(0x8040_0000), 9 << 60 | 0x80400);
        assert_eq!(satp_mode(satp_sv48(0x8040_0000)), 9);
        assert_eq!(satp_sv32(0x8040_0000), 0x8000_0000 | 0x80400);
    }
}
