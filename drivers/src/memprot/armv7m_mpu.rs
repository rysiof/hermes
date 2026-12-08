//! ARMv7-M MPU. Regions must be naturally aligned powers of two, so a domain's regions may
//! each take several. Privileged code keeps the default memory map wherever no region says
//! otherwise, so only user mode's view is limited.
//!
//! With NULL_POINTER_EXCEPTION_DETECTION_MPU a region just below the stack guard's, which wins over every
//! domain's, has the bottom of memory with no access for anyone, privileged code and user mode alike, and
//! domains have one region fewer: a null pointer's access is a MemManage fault, whatever domain is loaded.

use super::{Access, MemError, MemProtect, Region};
#[cfg(CONFIG_MPU_STACK_GUARD)]
use core::sync::atomic::AtomicBool;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use hermes_dt::chosen::memprot as node;
use hermes_kcore::mem::pow2_blocks;

const CTRL: *mut u32 = 0xe000_ed94 as *mut u32;
const RNR: *mut u32 = 0xe000_ed98 as *mut u32;
const RBAR: *mut u32 = 0xe000_ed9c as *mut u32;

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
/// The null pointer's region: the highest but the stack guard's, so that only that wins over it.
#[cfg(all(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_MPU, CONFIG_MPU_STACK_GUARD))]
const NULL: Option<usize> = Some(REGIONS - 2);
#[cfg(all(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_MPU, not(CONFIG_MPU_STACK_GUARD)))]
const NULL: Option<usize> = Some(REGIONS - 1);
#[cfg(not(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_MPU))]
const NULL: Option<usize> = None;

/// The regions a domain has, in order: all but the null pointer's.
fn domain_indices() -> impl Iterator<Item = usize> {
    (0..REGIONS).filter(|&index| Some(index) != NULL)
}
const SMALLEST: usize = 32;
/// The stack guard's region, the highest, which takes precedence wherever it overlaps another. It's
/// also a domain's last, as Zephyr's supervisor threads run with none of their domain's regions and
/// its user threads have no guard here: the guard borrows it while a kernel thread runs, and gives
/// it back for a user thread. See `set_stack_guard`.
#[cfg(CONFIG_MPU_STACK_GUARD)]
const GUARD: usize = REGIONS - 1;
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
#[cfg(any(CONFIG_MPU_STACK_GUARD, CONFIG_NULL_POINTER_EXCEPTION_DETECTION_MPU))]
const AP_NO_ACCESS: u32 = 0b000;

/// What the loaded domain has in the guard's region, RBAR and RASR, while the guard has it.
#[cfg(CONFIG_MPU_STACK_GUARD)]
static DOMAIN_TOP: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
/// Whether the guard's in the region now, rather than the domain.
#[cfg(CONFIG_MPU_STACK_GUARD)]
static GUARD_ON: AtomicBool = AtomicBool::new(false);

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

/// A region's RBAR and RASR.
fn region_words(base: usize, size: usize, access: Access) -> (u32, u32) {
    let (ap, xn) = match access {
        Access::ReadExecute => (AP_ALL_READ_ONLY, 0),
        Access::ReadOnly => (AP_ALL_READ_ONLY, RASR_XN),
        Access::ReadWrite => (AP_ALL_READ_WRITE, RASR_XN),
    };
    let size_field = size.trailing_zeros() - 1;
    (
        base as u32,
        RASR_ENABLE | size_field << RASR_SIZE_SHIFT | RASR_NORMAL_WRITE_BACK | ap << RASR_AP_SHIFT | xn,
    )
}

fn program(index: usize, rbar: u32, rasr: u32) {
    // The region is off while its base changes: first it's chosen and turned off with the base it has, then
    // given its new base and turned on. Each is one store-multiple of consecutive registers, RNR, RBAR and
    // RASR, then RBAR and RASR, so that nothing runs between choosing the region and writing it. QEMU 10.1
    // loses count of its software TLB's entries when a store to the system control space has to refill
    // that page after an instruction fetch from a page sharing its TLB slot pushed it out: the count wraps,
    // the TLB grows to its largest, and every MPU write after, each a TLB flush, clears megabytes. Separate
    // stores, as this was, were that pattern wherever this code shared the slot (docs/DESIGN.md §7.70,
    // afterwards).
    let had = BASES[index].swap(rbar, Relaxed);
    // SAFETY: MPU registers; these only change what user mode may access, and it's not running,
    // or what the stack guard covers, which isn't the stack this is on.
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!(
            "stm {select}, {{r0, r1, r2}}",
            "stm {base}, {{r3, r4}}",
            select = in(reg) RNR,
            base = in(reg) RBAR,
            in("r0") index as u32,
            in("r1") had,
            in("r2") 0u32,
            in("r3") rbar,
            in("r4") rasr,
            options(nostack, preserves_flags),
        );
    }
    #[cfg(not(target_arch = "arm"))]
    let _ = (had, rasr);
}

/// Each region's base as last written, so that turning it off doesn't move it.
static BASES: [AtomicU32; REGIONS] = [const { AtomicU32::new(0) }; REGIONS];

/// A domain's region `index`: the guard's is kept aside while the guard has it.
fn write_domain_region(index: usize, rbar: u32, rasr: u32) {
    #[cfg(CONFIG_MPU_STACK_GUARD)]
    if index == GUARD {
        DOMAIN_TOP[0].store(rbar, Relaxed);
        DOMAIN_TOP[1].store(rasr, Relaxed);
        if GUARD_ON.load(Relaxed) {
            return;
        }
    }
    program(index, rbar, rasr);
}

fn disable_region(index: usize) {
    write_domain_region(index, 0, 0);
}

pub struct Mpu;

impl MemProtect for Mpu {
    const SCARCE_POWER_OF_TWO_REGIONS: bool = true;

    fn init() {
        for index in 0..REGIONS {
            disable_region(index);
        }
        #[cfg(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_MPU)]
        {
            const SIZE: usize = hermes_config::CORTEX_M_NULL_POINTER_EXCEPTION_PAGE_SIZE;
            const {
                assert!(
                    SIZE.is_power_of_two() && SIZE >= SMALLEST,
                    "CORTEX_M_NULL_POINTER_EXCEPTION_PAGE_SIZE is a power of two, 32 or more"
                )
            };
            let size_field = SIZE.trailing_zeros() - 1;
            program(
                NULL.expect("the null pointer's region"),
                0,
                RASR_ENABLE | size_field << RASR_SIZE_SHIFT | AP_NO_ACCESS << RASR_AP_SHIFT | RASR_XN,
            );
        }
        // SAFETY: with no region on and the default map for privileged code, the kernel sees
        // no change. User mode isn't running yet, and can reach nothing until a domain is on.
        unsafe { CTRL.write_volatile(CTRL_ENABLE | CTRL_PRIVILEGED_DEFAULT_MAP) };
    }

    fn update_domain(_domain: u16, regions: &[Region]) -> Result<(), MemError> {
        let needed: usize = regions.iter().map(|r| blocks(*r).count()).sum();
        if needed > domain_indices().count() {
            return Err(MemError::TooManyRegions);
        }
        Ok(())
    }

    fn destroy_domain(_domain: u16) {}

    fn activate(_domain: u16, regions: &[Region]) {
        let mut indices = domain_indices();
        for region in regions {
            for (base, size) in blocks(*region) {
                let (rbar, rasr) = region_words(base, size, region.access);
                write_domain_region(indices.next().expect("checked by update_domain"), rbar, rasr);
            }
        }
        for index in indices {
            disable_region(index);
        }
    }

    fn deactivate() {
        for index in domain_indices() {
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

    /// The guard takes the highest region from the domain while a kernel thread runs, as nothing a
    /// domain has there is for the kernel, and gives it back for a user thread, which has no guard.
    #[cfg(CONFIG_MPU_STACK_GUARD)]
    fn set_stack_guard(start: usize) {
        if start == 0 {
            GUARD_ON.store(false, Relaxed);
            program(GUARD, DOMAIN_TOP[0].load(Relaxed), DOMAIN_TOP[1].load(Relaxed));
        } else {
            debug_assert!(start.is_multiple_of(GUARD_SIZE));
            GUARD_ON.store(true, Relaxed);
            let size_field = GUARD_SIZE.trailing_zeros() - 1;
            program(
                GUARD,
                start as u32,
                RASR_ENABLE
                    | size_field << RASR_SIZE_SHIFT
                    | RASR_NORMAL_WRITE_BACK
                    | AP_NO_ACCESS << RASR_AP_SHIFT
                    | RASR_XN,
            );
        }
        // SAFETY: barriers only, so the region is in force before the thread runs.
        unsafe { core::arch::asm!("dsb", "isb", options(nostack)) };
    }
}
