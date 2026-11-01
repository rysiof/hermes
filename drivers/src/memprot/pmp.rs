//! RISC-V physical memory protection. Machine mode ignores it unless entries are locked, so
//! it says only what user mode can do, and with any entry implemented, user mode can do
//! nothing outside the entries. Each region takes two entries in top-of-range mode, or one if
//! it starts where the one before it ended, as most of an image does: a U54 only has eight.

use super::{Access, MemError, MemProtect, Region};
use core::arch::asm;
use hermes_dt::chosen::memprot as node;

const ENTRIES: usize = node::REGIONS as usize;
/// Each takes one entry at the very least.
const MAX_REGIONS: usize = ENTRIES;
/// How many configuration bytes there are registers for, of which any past `ENTRIES` read as zero.
const CFG_BYTES: usize = 16;

const CFG_R: u8 = 1 << 0;
const CFG_W: u8 = 1 << 1;
const CFG_X: u8 = 1 << 2;
const CFG_TOR: u8 = 1 << 3;

/// One entry's address register. They can't be indexed, as CSR numbers are immediates.
fn write_addr(index: usize, value: usize) {
    macro_rules! dispatch {
        ($($n:literal),*) => {
            match index {
                // SAFETY: these registers only affect user mode, which isn't running.
                $($n => unsafe { asm!(concat!("csrw pmpaddr", $n, ", {}"), in(reg) value) },)*
                _ => unreachable!(),
            }
        };
    }
    dispatch!(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
}

#[cfg(target_pointer_width = "64")]
fn write_cfg(cfg: &[u8; CFG_BYTES]) {
    let words = [
        u64::from_le_bytes(cfg[..8].try_into().unwrap()) as usize,
        u64::from_le_bytes(cfg[8..16].try_into().unwrap()) as usize,
    ];
    // SAFETY: as in `write_addr`. On RV64 only the even registers exist.
    unsafe { asm!("csrw pmpcfg0, {}", in(reg) words[0]) };
    if ENTRIES > 8 {
        // SAFETY: as above.
        unsafe { asm!("csrw pmpcfg2, {}", in(reg) words[1]) };
    }
}

#[cfg(target_pointer_width = "32")]
fn write_cfg(cfg: &[u8; CFG_BYTES]) {
    let word = |at: usize| u32::from_le_bytes(cfg[at..at + 4].try_into().unwrap()) as usize;
    // SAFETY: as in `write_addr`.
    unsafe { asm!("csrw pmpcfg0, {}", "csrw pmpcfg1, {}", in(reg) word(0), in(reg) word(4)) };
    if ENTRIES > 8 {
        // SAFETY: as above.
        unsafe { asm!("csrw pmpcfg2, {}", "csrw pmpcfg3, {}", in(reg) word(8), in(reg) word(12)) };
    }
}

/// Regions by where they start, so that those that meet are next to each other.
fn in_order(regions: &[Region]) -> ([Region; MAX_REGIONS], usize) {
    let mut sorted = [Region::new(0, 0, Access::ReadOnly); MAX_REGIONS];
    let count = regions.len().min(MAX_REGIONS);
    sorted[..count].copy_from_slice(&regions[..count]);
    sorted[..count].sort_unstable_by_key(|region| region.start);
    (sorted, count)
}

pub struct Pmp;

impl MemProtect for Pmp {
    fn init() {
        const {
            assert!(
                ENTRIES == 8 || ENTRIES == 16,
                "only PMPs of 8 or 16 entries are handled"
            )
        };
        write_cfg(&[0; CFG_BYTES]);
    }

    fn update_domain(_domain: u16, regions: &[Region]) -> Result<(), MemError> {
        if regions.len() > MAX_REGIONS {
            return Err(MemError::TooManyRegions);
        }
        let (sorted, count) = in_order(regions);
        let mut used = 0;
        let mut end = None;
        for region in &sorted[..count] {
            used += if end == Some(region.start) { 1 } else { 2 };
            end = Some(region.start + region.size);
        }
        if used > ENTRIES {
            return Err(MemError::TooManyRegions);
        }
        Ok(())
    }

    fn destroy_domain(_domain: u16) {}

    fn activate(_domain: u16, regions: &[Region]) {
        let mut cfg = [0; CFG_BYTES];
        // Off first, so no half-programmed entry is ever in force.
        write_cfg(&cfg);
        let (sorted, count) = in_order(regions);
        let mut index = 0;
        let mut end = None;
        for region in &sorted[..count] {
            // Whatever's in the entry before a top-of-range entry is where it starts from.
            if end != Some(region.start) {
                write_addr(index, region.start >> 2);
                index += 1;
            }
            end = Some(region.start + region.size);
            write_addr(index, (region.start + region.size) >> 2);
            cfg[index] = CFG_TOR
                | match region.access {
                    Access::ReadExecute => CFG_R | CFG_X,
                    Access::ReadOnly => CFG_R,
                    Access::ReadWrite => CFG_R | CFG_W,
                };
            index += 1;
        }
        write_cfg(&cfg);
    }

    fn deactivate() {
        write_cfg(&[0; CFG_BYTES]);
    }

    /// Machine mode can run anything, and PMP can't take that away without locking entries.
    fn set_kernel_executable(_start: usize, _size: usize, _executable: bool) -> Result<(), MemError> {
        Ok(())
    }
}
