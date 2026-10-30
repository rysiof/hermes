//! ARMv7-M MPU. Regions must be naturally aligned powers of two, so a domain's regions may
//! each take several. Privileged code keeps the default memory map wherever no region says
//! otherwise, so only user mode's view is limited.

use super::{Access, MemError, MemProtect, Region};
use hermes_dt::chosen::memprot as node;
use hermes_kcore::mem::pow2_blocks;

const CTRL: *mut u32 = 0xe000_ed94 as *mut u32;
const RNR: *mut u32 = 0xe000_ed98 as *mut u32;
const RBAR: *mut u32 = 0xe000_ed9c as *mut u32;
const RASR: *mut u32 = 0xe000_eda0 as *mut u32;

const CTRL_ENABLE: u32 = 1 << 0;
const CTRL_PRIVILEGED_DEFAULT_MAP: u32 = 1 << 2;

const RASR_ENABLE: u32 = 1 << 0;
const RASR_SIZE_SHIFT: u32 = 1;
const RASR_NORMAL_WRITE_BACK: u32 = (1 << 17) | (1 << 16);
const RASR_AP_SHIFT: u32 = 24;
const RASR_XN: u32 = 1 << 28;
const AP_ALL_READ_WRITE: u32 = 0b011;
const AP_ALL_READ_ONLY: u32 = 0b110;

const REGIONS: usize = node::REGIONS as usize;
const SMALLEST: usize = 32;

/// A region's blocks. The image's own region, at the bottom of the address space, rounds up
/// to one block: past the image is unused flash, so there's nothing to hide.
fn blocks(region: Region) -> impl Iterator<Item = (usize, usize)> {
    let (start, size) = if region.start == 0 {
        (0, region.size.next_power_of_two())
    } else {
        (region.start, region.size)
    };
    pow2_blocks(start, size, SMALLEST)
}

fn write_region(index: usize, base: usize, size: usize, access: Access) {
    let (ap, xn) = match access {
        Access::ReadExecute => (AP_ALL_READ_ONLY, 0),
        Access::ReadOnly => (AP_ALL_READ_ONLY, RASR_XN),
        Access::ReadWrite => (AP_ALL_READ_WRITE, RASR_XN),
    };
    let size_field = size.trailing_zeros() - 1;
    // SAFETY: MPU registers; these only change what user mode may access, and it's not
    // running. The region is off while its base changes.
    unsafe {
        RNR.write_volatile(index as u32);
        RASR.write_volatile(0);
        RBAR.write_volatile(base as u32);
        RASR.write_volatile(
            RASR_ENABLE | size_field << RASR_SIZE_SHIFT | RASR_NORMAL_WRITE_BACK | ap << RASR_AP_SHIFT | xn,
        );
    }
}

fn disable_region(index: usize) {
    // SAFETY: as in `write_region`.
    unsafe {
        RNR.write_volatile(index as u32);
        RASR.write_volatile(0);
    }
}

pub struct Mpu;

impl MemProtect for Mpu {
    const SCARCE_POWER_OF_TWO_REGIONS: bool = true;

    fn init() {
        for index in 0..REGIONS {
            disable_region(index);
        }
        // SAFETY: with no region on and the default map for privileged code, the kernel sees
        // no change. User mode isn't running yet, and can reach nothing until a domain is on.
        unsafe { CTRL.write_volatile(CTRL_ENABLE | CTRL_PRIVILEGED_DEFAULT_MAP) };
    }

    fn update_domain(_domain: u16, regions: &[Region]) -> Result<(), MemError> {
        let needed: usize = regions.iter().map(|r| blocks(*r).count()).sum();
        if needed > REGIONS {
            return Err(MemError::TooManyRegions);
        }
        Ok(())
    }

    fn destroy_domain(_domain: u16) {}

    fn activate(_domain: u16, regions: &[Region]) {
        let mut index = 0;
        for region in regions {
            for (base, size) in blocks(*region) {
                write_region(index, base, size, region.access);
                index += 1;
            }
        }
        while index < REGIONS {
            disable_region(index);
            index += 1;
        }
    }

    fn deactivate() {
        for index in 0..REGIONS {
            disable_region(index);
        }
    }

    /// Privileged code can run from RAM under the default map, and the region couldn't be
    /// made read-only for it without using up registers user mode needs.
    fn set_kernel_executable(_start: usize, _size: usize, _executable: bool) -> Result<(), MemError> {
        Ok(())
    }
}
