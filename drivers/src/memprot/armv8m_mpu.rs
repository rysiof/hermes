//! Armv8-M MPU, PMSAv8. A region is any range to a 32-byte granule, a base and an inclusive limit, so
//! each of a domain's takes one register, and there are no subregions to play with. Memory two
//! regions cover at once is a fault, even for reads, which the domain's own rules already keep from
//! happening: see `RegionSet::add`. Privileged code keeps the default memory map wherever no region
//! says otherwise, so only user mode's view is limited. On this CPU, which stays in Secure state,
//! these registers are the Secure MPU's, which is the one that applies.

use super::{Access, MemError, MemProtect, Region};
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use hermes_dt::chosen::memprot as node;

const CTRL: *mut u32 = 0xe000_ed94 as *mut u32;
const RNR: *mut u32 = 0xe000_ed98 as *mut u32;
const MAIR0: *mut u32 = 0xe000_edc0 as *mut u32;

const CTRL_ENABLE: u32 = 1 << 0;
const CTRL_PRIVILEGED_DEFAULT_MAP: u32 = 1 << 2;

const RBAR_XN: u32 = 1 << 0;
const RBAR_AP_SHIFT: u32 = 1;
const AP_ALL_READ_WRITE: u32 = 0b01;
const AP_ALL_READ_ONLY: u32 = 0b11;
const RLAR_ENABLE: u32 = 1 << 0;

/// Attribute 0, the only one regions use: normal memory, write-back, whether reading or writing.
const MAIR_NORMAL_WRITE_BACK: u32 = 0xff;

const REGIONS: usize = node::REGIONS as usize;
const GRANULE: usize = 32;

fn write_region(index: usize, region: Region) {
    let (ap, xn) = match region.access {
        Access::ReadExecute => (AP_ALL_READ_ONLY, 0),
        Access::ReadOnly => (AP_ALL_READ_ONLY, RBAR_XN),
        Access::ReadWrite => (AP_ALL_READ_WRITE, RBAR_XN),
    };
    let limit = region.start + region.size - GRANULE;
    // The region is off, as `activate` turned it off first, so its base can change before its limit.
    select_and_write(
        index,
        region.start as u32 | ap << RBAR_AP_SHIFT | xn,
        limit as u32 | RLAR_ENABLE,
    );
}

fn disable_region(index: usize) {
    select_and_write(index, 0, 0);
}

/// RNR, RBAR and RLAR, which are consecutive, in one store-multiple, so that nothing runs between choosing
/// the region and writing it. QEMU 10.1 loses count of its software TLB's entries when a store to the
/// system control space has to refill that page after an instruction fetch from a page sharing its TLB
/// slot pushed it out (into the victim TLB, which an MMIO page never hits, and is then counted out twice):
/// the count wraps, the TLB grows to its largest, and every later MPU write, each a TLB flush, clears
/// megabytes. Choosing the region with RNR and then writing it with separate stores, as this did, was
/// exactly that pattern whenever this code shared that slot (docs/DESIGN.md §7.70, afterwards).
fn select_and_write(index: usize, rbar: u32, rlar: u32) {
    // SAFETY: MPU registers; these only change what user mode may access, and it's not running.
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!(
            "stm {base}, {{r0, r1, r2}}",
            base = in(reg) RNR,
            in("r0") index as u32,
            in("r1") rbar,
            in("r2") rlar,
            options(nostack, preserves_flags),
        );
    }
    #[cfg(not(target_arch = "arm"))]
    let _ = (index, rbar, rlar);
}

/// How many regions the last domain turned on: only those need turning off again, and on QEMU each MPU
/// write is a TLB flush.
static ENABLED: AtomicUsize = AtomicUsize::new(REGIONS);

pub struct Mpu;

impl MemProtect for Mpu {
    fn init() {
        for index in 0..REGIONS {
            disable_region(index);
        }
        ENABLED.store(0, Relaxed);
        // SAFETY: with no region on and the default map for privileged code, the kernel sees
        // no change. User mode isn't running yet, and can reach nothing until a domain is on.
        unsafe {
            MAIR0.write_volatile(MAIR_NORMAL_WRITE_BACK);
            CTRL.write_volatile(CTRL_ENABLE | CTRL_PRIVILEGED_DEFAULT_MAP);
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
        // Everything old goes first, as for a moment it could overlap something new.
        Self::deactivate();
        for (index, region) in regions.iter().enumerate() {
            write_region(index, *region);
        }
        ENABLED.store(regions.len(), Relaxed);
    }

    fn deactivate() {
        for index in 0..ENABLED.swap(0, Relaxed) {
            disable_region(index);
        }
    }

    /// Privileged code can run from RAM under the default map, and the region couldn't be
    /// made read-only for it without using up registers user mode needs.
    fn set_kernel_executable(_start: usize, _size: usize, _executable: bool) -> Result<(), MemError> {
        Ok(())
    }
}
