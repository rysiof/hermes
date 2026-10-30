//! RISC-V physical memory protection. Machine mode ignores it unless entries are locked, so
//! it says only what user mode can do, and with any entry implemented, user mode can do
//! nothing outside the entries. Each region takes two entries in top-of-range mode.

use super::{Access, MemError, MemProtect, Region};
use core::arch::asm;
use hermes_dt::chosen::memprot as node;

const ENTRIES: usize = node::REGIONS as usize;
const MAX_REGIONS: usize = ENTRIES / 2;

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
fn write_cfg(cfg: &[u8; ENTRIES]) {
    let words = [
        u64::from_le_bytes(cfg[..8].try_into().unwrap()) as usize,
        u64::from_le_bytes(cfg[8..16].try_into().unwrap()) as usize,
    ];
    // SAFETY: as in `write_addr`. On RV64 only the even registers exist.
    unsafe { asm!("csrw pmpcfg0, {}", "csrw pmpcfg2, {}", in(reg) words[0], in(reg) words[1]) };
}

#[cfg(target_pointer_width = "32")]
fn write_cfg(cfg: &[u8; ENTRIES]) {
    let word = |at: usize| u32::from_le_bytes(cfg[at..at + 4].try_into().unwrap()) as usize;
    // SAFETY: as in `write_addr`.
    unsafe {
        asm!(
            "csrw pmpcfg0, {}", "csrw pmpcfg1, {}", "csrw pmpcfg2, {}", "csrw pmpcfg3, {}",
            in(reg) word(0), in(reg) word(4), in(reg) word(8), in(reg) word(12),
        )
    };
}

pub struct Pmp;

impl MemProtect for Pmp {
    fn init() {
        const { assert!(ENTRIES == 16, "only 16-entry PMPs are handled") };
        write_cfg(&[0; ENTRIES]);
    }

    fn update_domain(_domain: u16, regions: &[Region]) -> Result<(), MemError> {
        if regions.len() > MAX_REGIONS {
            return Err(MemError::TooManyRegions);
        }
        Ok(())
    }

    fn destroy_domain(_domain: u16) {}

    fn activate(_domain: u16, regions: &[Region]) {
        let mut cfg = [0; ENTRIES];
        // Off first, so no half-programmed entry is ever in force.
        write_cfg(&cfg);
        for (index, region) in regions.iter().enumerate() {
            write_addr(index * 2, region.start >> 2);
            write_addr(index * 2 + 1, (region.start + region.size) >> 2);
            cfg[index * 2 + 1] = CFG_TOR
                | match region.access {
                    Access::ReadExecute => CFG_R | CFG_X,
                    Access::ReadOnly => CFG_R,
                    Access::ReadWrite => CFG_R | CFG_W,
                };
        }
        write_cfg(&cfg);
    }

    fn deactivate() {
        write_cfg(&[0; ENTRIES]);
    }

    /// Machine mode can run anything, and PMP can't take that away without locking entries.
    fn set_kernel_executable(_start: usize, _size: usize, _executable: bool) -> Result<(), MemError> {
        Ok(())
    }
}
