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
/// The stack guard's region, the highest, which takes precedence wherever it overlaps another.
#[cfg(CONFIG_MPU_STACK_GUARD)]
const GUARD: usize = REGIONS - 1;
/// What's left for user mode's domains.
const DOMAIN_REGIONS: usize = if cfg!(CONFIG_MPU_STACK_GUARD) {
    REGIONS - 1
} else {
    REGIONS
};
/// The guard: the smallest region, which is as big as the frame an exception stacks, or with an FP
/// context, Zephyr's MPU_STACK_GUARD_MIN_SIZE_FLOAT, for the 27 words of that frame.
#[cfg(all(CONFIG_MPU_STACK_GUARD, CONFIG_FPU))]
const GUARD_SIZE: usize = hermes_config::MPU_STACK_GUARD_MIN_SIZE_FLOAT as usize;
#[cfg(all(CONFIG_MPU_STACK_GUARD, not(CONFIG_FPU)))]
const GUARD_SIZE: usize = SMALLEST;
#[cfg(CONFIG_MPU_STACK_GUARD)]
const _: () = assert!(
    GUARD_SIZE.is_power_of_two() && GUARD_SIZE >= SMALLEST,
    "an MPU region is a power of two, of 32 bytes or more"
);
/// No access, privileged or not.
#[cfg(CONFIG_MPU_STACK_GUARD)]
const AP_NO_ACCESS: u32 = 0b000;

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
        if needed > DOMAIN_REGIONS {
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
        while index < DOMAIN_REGIONS {
            disable_region(index);
            index += 1;
        }
    }

    fn deactivate() {
        for index in 0..DOMAIN_REGIONS {
            disable_region(index);
        }
    }

    /// Privileged code can run from RAM under the default map, and the region couldn't be
    /// made read-only for it without using up registers user mode needs.
    fn set_kernel_executable(_start: usize, _size: usize, _executable: bool) -> Result<(), MemError> {
        Ok(())
    }

    #[cfg(CONFIG_MPU_STACK_GUARD)]
    const STACK_GUARD_SIZE: usize = GUARD_SIZE;

    #[cfg(CONFIG_MPU_STACK_GUARD)]
    fn set_stack_guard(start: usize) {
        if start == 0 {
            disable_region(GUARD);
            return;
        }
        debug_assert!(start.is_multiple_of(GUARD_SIZE));
        let size_field = GUARD_SIZE.trailing_zeros() - 1;
        // SAFETY: MPU registers. This runs in PendSV, on MSP, and the region is only ever over the
        // stack of the thread about to run, not the one this is on. Off while its base changes, and
        // the barriers have it in force before that thread runs.
        unsafe {
            RNR.write_volatile(GUARD as u32);
            RASR.write_volatile(0);
            RBAR.write_volatile(start as u32);
            RASR.write_volatile(
                RASR_ENABLE
                    | size_field << RASR_SIZE_SHIFT
                    | RASR_NORMAL_WRITE_BACK
                    | AP_NO_ACCESS << RASR_AP_SHIFT
                    | RASR_XN,
            );
            core::arch::asm!("dsb", "isb", options(nostack));
        }
    }
}
