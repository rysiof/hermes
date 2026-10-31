//! Armv8-R MPU, at EL1. A region has a base and a limit, so one region is one region, at a 64-byte
//! granule, but no two may overlap anywhere an access lands, or that access faults. Privileged code
//! keeps the default memory map wherever no region says otherwise, so only user mode's view is limited.

use super::{Access, MemError, MemProtect, Region};
use core::arch::asm;
use hermes_dt::chosen::memprot as node;

const REGIONS: usize = node::REGIONS as usize;

const PRBAR_XN: u32 = 1 << 0;
const PRBAR_AP_ALL_READ_WRITE: u32 = 0b01 << 1;
const PRBAR_AP_ALL_READ_ONLY: u32 = 0b11 << 1;
const PRLAR_ENABLE: u32 = 1 << 0;
/// The attribute index is left at zero, which is this in MAIR0: Normal, write-back, for all of it.
const MAIR_NORMAL_WRITE_BACK: u32 = 0xff;
const GRANULE_MASK: u32 = !63;

const SCTLR_MPU: u32 = 1 << 0;
const SCTLR_BACKGROUND: u32 = 1 << 17;

fn select(index: usize) {
    // SAFETY: PRSELR says which region the next two registers mean.
    unsafe { asm!("mcr p15, 0, {}, c6, c2, 1", "isb", in(reg) index as u32, options(nostack)) };
}

fn disable_region(index: usize) {
    select(index);
    // SAFETY: PRLAR. The kernel falls back on the default map for what the region covered.
    unsafe { asm!("mcr p15, 0, {}, c6, c3, 1", in(reg) 0u32, options(nostack)) };
}

fn write_region(index: usize, region: Region) {
    let access = match region.access {
        Access::ReadExecute => PRBAR_AP_ALL_READ_ONLY,
        Access::ReadOnly => PRBAR_AP_ALL_READ_ONLY | PRBAR_XN,
        Access::ReadWrite => PRBAR_AP_ALL_READ_WRITE | PRBAR_XN,
    };
    let base = region.start as u32 & GRANULE_MASK;
    let limit = (region.start + region.size - 1) as u32 & GRANULE_MASK;
    select(index);
    // SAFETY: PRBAR and PRLAR, of a region that's off: these only change what user mode may access,
    // and it's not running. They take effect together, as the region goes on.
    unsafe {
        asm!("mcr p15, 0, {}, c6, c3, 0", in(reg) base | access, options(nostack));
        asm!("mcr p15, 0, {}, c6, c3, 1", in(reg) limit | PRLAR_ENABLE, options(nostack));
    }
}

fn disable_all() {
    for index in 0..REGIONS {
        disable_region(index);
    }
}

pub struct Mpu;

impl MemProtect for Mpu {
    fn init() {
        disable_all();
        // SAFETY: with no region on and the default map for privileged code, the kernel sees no
        // change. User mode isn't running yet, and can reach nothing until a domain is on. MAIR0
        // only matters to regions, of which there are none.
        unsafe {
            asm!("mcr p15, 0, {}, c10, c2, 0", in(reg) MAIR_NORMAL_WRITE_BACK, options(nostack));
            asm!(
                "dsb",
                "mrc p15, 0, {0}, c1, c0, 0",
                "orr {0}, {0}, {1}",
                "mcr p15, 0, {0}, c1, c0, 0",
                "isb",
                out(reg) _,
                in(reg) SCTLR_MPU | SCTLR_BACKGROUND,
                options(nostack),
            );
        }
    }

    fn update_domain(_domain: u16, regions: &[Region]) -> Result<(), MemError> {
        if regions.len() > REGIONS {
            return Err(MemError::TooManyRegions);
        }
        Ok(())
    }

    fn destroy_domain(_domain: u16) {}

    fn activate(_domain: u16, regions: &[Region]) {
        // All off first, so that an old region and a new one never overlap under the kernel's feet.
        disable_all();
        for (index, region) in regions.iter().enumerate() {
            write_region(index, *region);
        }
        // SAFETY: only makes sure the above are in effect from here on.
        unsafe { asm!("dsb", "isb", options(nostack)) };
    }

    fn deactivate() {
        disable_all();
        // SAFETY: as above.
        unsafe { asm!("dsb", "isb", options(nostack)) };
    }

    /// Privileged code can run from RAM under the default map, and the region couldn't be made
    /// read-only for it without getting in the way of what's beside it.
    fn set_kernel_executable(_start: usize, _size: usize, _executable: bool) -> Result<(), MemError> {
        Ok(())
    }
}
