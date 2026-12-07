//! RISC-V physical memory protection. Machine mode ignores it unless entries are locked, so
//! it says only what user mode can do, and with any entry implemented, user mode can do
//! nothing outside the entries. Each region takes two entries in top-of-range mode, or one if
//! it starts where the one before it ended, as most of an image does: a U54 only has eight.
//!
//! With PMP_STACK_GUARD, the first two entries are the stack guard's while a kernel thread runs. The
//! first is a naturally aligned power of two with no access over the bottom of its stack, the second
//! all of memory with every access, and mstatus.MPRV is set with MPP user mode, so that machine mode's
//! loads and stores are held to them as user mode's would be. Being first, they decide every access,
//! whatever domain is still loaded behind them. A trap sets MPP to machine mode, so handlers aren't
//! held to anything, and an `mret` to a kernel thread puts MPP back to user mode by itself. For a user
//! thread, which has no guard, the domain gets its own first two entries back, and MPRV is clear, as
//! an `mret` to user mode leaves it anyway. So a domain has every entry, as in Zephyr, whose
//! supervisor threads run with only the guard's entries, and whose user threads with only their
//! domain's and their own stack's.
//!
//! With NULL_POINTER_EXCEPTION_DETECTION_PMP, entry 0 is a locked one with no access over the bottom of
//! memory, which machine mode is held to as well, so a null pointer's access faults wherever it's made.
//! Everything else moves up one: the guard has entries 1 and 2, and a domain one entry fewer.

use super::{Access, MemError, MemProtect, Region};
use core::arch::asm;
#[cfg(CONFIG_PMP_STACK_GUARD)]
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use hermes_dt::chosen::memprot as node;

const ENTRIES: usize = node::REGIONS as usize;
/// The entries below the guard's and a domain's: the null pointer's.
#[cfg(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_PMP)]
const BASE: usize = 1;
#[cfg(not(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_PMP))]
const BASE: usize = 0;
/// Each takes one entry at the very least.
const MAX_REGIONS: usize = ENTRIES - BASE;
/// How many configuration bytes there are registers for, of which any past `ENTRIES` read as zero.
const CFG_BYTES: usize = 16;

const CFG_R: u8 = 1 << 0;
const CFG_W: u8 = 1 << 1;
const CFG_X: u8 = 1 << 2;
const CFG_TOR: u8 = 1 << 3;
#[cfg(CONFIG_PMP_STACK_GUARD)]
const CFG_NAPOT: u8 = 3 << 3;

/// Entries the stack guard borrows from the domain while a kernel thread runs.
#[cfg(CONFIG_PMP_STACK_GUARD)]
const GUARD_ENTRIES: usize = 2;
#[cfg(CONFIG_PMP_STACK_GUARD)]
const GUARD_SIZE: usize = hermes_config::PMP_STACK_GUARD_MIN_SIZE as usize;
#[cfg(CONFIG_PMP_STACK_GUARD)]
const _: () = assert!(
    GUARD_SIZE.is_power_of_two() && GUARD_SIZE >= 8,
    "PMP_STACK_GUARD_MIN_SIZE is a power of two, of 8 bytes or more"
);
#[cfg(CONFIG_PMP_STACK_GUARD)]
const MSTATUS_MPRV: usize = 1 << 17;
#[cfg(CONFIG_PMP_STACK_GUARD)]
const MSTATUS_MPP: usize = 3 << 11;
/// The guard's two configuration bytes, in `pmpcfg0` just above any below them.
#[cfg(CONFIG_PMP_STACK_GUARD)]
const GUARD_CFG_BITS: usize = 0xffff << (8 * BASE);
#[cfg(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_PMP)]
const CFG_LOCKED: u8 = 1 << 7;

/// Each hart has its own PMP, and so its own guard and its own domain behind it.
#[cfg(CONFIG_PMP_STACK_GUARD)]
const HARTS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;
/// Whether the guard has the first two entries of this hart's PMP now, rather than the domain.
#[cfg(CONFIG_PMP_STACK_GUARD)]
static GUARD_ON: [AtomicBool; HARTS] = [const { AtomicBool::new(false) }; HARTS];
/// This hart's domain's first two entries, their addresses and their configuration bytes, kept for
/// when the guard gives them back.
#[cfg(CONFIG_PMP_STACK_GUARD)]
static DOMAIN_LOW: [[AtomicUsize; 3]; HARTS] = [const { [const { AtomicUsize::new(0) }; 3] }; HARTS];

/// This hart's slot in the guard's state. Only this hart touches it, with interrupts masked or from
/// its own trap.
#[cfg(CONFIG_PMP_STACK_GUARD)]
fn here() -> usize {
    #[cfg(CONFIG_SMP)]
    {
        use hermes_arch_api::Arch;
        hermes_arch::Cpu::cpu_id()
    }
    #[cfg(not(CONFIG_SMP))]
    0
}

/// A domain's entry `index`, counted from its first, its address kept aside if it's one the guard has.
fn write_domain_addr(index: usize, value: usize) {
    #[cfg(CONFIG_PMP_STACK_GUARD)]
    if index < GUARD_ENTRIES {
        DOMAIN_LOW[here()][index].store(value, Relaxed);
        if GUARD_ON[here()].load(Relaxed) {
            return;
        }
    }
    write_addr(BASE + index, value);
}

/// A domain's configuration bytes, as they're to be written: with the guard's in place of its first
/// two while it has them, which are kept aside.
#[cfg(CONFIG_PMP_STACK_GUARD)]
fn with_guard(cfg: &mut [u8; CFG_BYTES]) {
    DOMAIN_LOW[here()][2].store(usize::from(cfg[BASE]) | usize::from(cfg[BASE + 1]) << 8, Relaxed);
    if GUARD_ON[here()].load(Relaxed) {
        let word: usize;
        // SAFETY: reads a CSR.
        unsafe { asm!("csrr {}, pmpcfg0", out(reg) word) };
        cfg[BASE] = (word >> (8 * BASE)) as u8;
        cfg[BASE + 1] = (word >> (8 * BASE + 8)) as u8;
    }
}

#[cfg(not(CONFIG_PMP_STACK_GUARD))]
fn with_guard(_cfg: &mut [u8; CFG_BYTES]) {}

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

/// The null pointer's entry's configuration byte, which every write of the bytes keeps.
#[cfg(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_PMP)]
const NULL_CFG: u8 = CFG_LOCKED | 3 << 3;

#[cfg(target_pointer_width = "64")]
fn write_cfg(cfg: &[u8; CFG_BYTES]) {
    #[cfg(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_PMP)]
    let cfg = &{
        let mut with_null = *cfg;
        with_null[0] = NULL_CFG;
        with_null
    };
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
    #[cfg(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_PMP)]
    let cfg = &{
        let mut with_null = *cfg;
        with_null[0] = NULL_CFG;
        with_null
    };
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

/// Puts a domain's regions in force for user mode, on this hart.
fn load(regions: &[Region]) {
    let mut cfg = [0; CFG_BYTES];
    // Off first, so no half-programmed entry is ever in force. The guard's stay as they are: a
    // kernel thread can change the domain that's loaded.
    with_guard(&mut cfg);
    write_cfg(&cfg);
    cfg = [0; CFG_BYTES];
    let (sorted, count) = in_order(regions);
    let mut index = 0;
    let mut end = None;
    for region in &sorted[..count] {
        // Whatever's in the entry before a top-of-range entry is where it starts from.
        if end != Some(region.start) {
            write_domain_addr(index, region.start >> 2);
            index += 1;
        }
        end = Some(region.start + region.size);
        write_domain_addr(index, (region.start + region.size) >> 2);
        cfg[BASE + index] = CFG_TOR
            | match region.access {
                Access::ReadExecute => CFG_R | CFG_X,
                Access::ReadOnly => CFG_R,
                Access::ReadWrite => CFG_R | CFG_W,
            };
        index += 1;
    }
    with_guard(&mut cfg);
    write_cfg(&cfg);
}

/// No domain's regions in force on this hart, so user mode can reach nothing.
fn unload() {
    let mut cfg = [0; CFG_BYTES];
    with_guard(&mut cfg);
    write_cfg(&cfg);
}

/// With several harts, what each needs to put its domain's entries back by itself, from an interrupt the
/// hart holding the kernel's lock is waiting for: see `MemProtect::reload`. Each hart has its own PMP, so
/// a domain changing on one says nothing to the others until they're told.
#[cfg(all(CONFIG_SMP, CONFIG_USERSPACE))]
mod published {
    use super::{Access, MAX_REGIONS, Region};
    use core::sync::atomic::{AtomicUsize, Ordering};

    const DOMAINS: usize = hermes_config::MAX_DOMAINS as usize;
    const HARTS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;

    /// A region as two words: where it starts, and where it ends with its access in the low bits, which
    /// the end of a region, a multiple of the granule, doesn't use.
    struct Domain {
        count: AtomicUsize,
        regions: [[AtomicUsize; 2]; MAX_REGIONS],
    }

    static DOMAINS_NOW: [Domain; DOMAINS] = [const {
        Domain {
            count: AtomicUsize::new(0),
            regions: [const { [AtomicUsize::new(0), AtomicUsize::new(0)] }; MAX_REGIONS],
        }
    }; DOMAINS];

    /// Each hart's domain, plus one, or zero for none: written only by that hart.
    static ACTIVE: [AtomicUsize; HARTS] = [const { AtomicUsize::new(0) }; HARTS];

    fn hart() -> usize {
        use hermes_arch_api::Arch;
        hermes_arch::Cpu::cpu_id()
    }

    /// Under the kernel's lock, before any hart is told. A domain that's gone has none.
    pub fn set(domain: u16, regions: &[Region]) {
        let domain = &DOMAINS_NOW[domain as usize];
        for (slot, region) in domain.regions.iter().zip(regions) {
            let access = match region.access {
                Access::ReadExecute => 0,
                Access::ReadOnly => 1,
                Access::ReadWrite => 2,
            };
            slot[0].store(region.start, Ordering::Relaxed);
            slot[1].store((region.start + region.size) | access, Ordering::Relaxed);
        }
        domain.count.store(regions.len(), Ordering::Release);
    }

    pub fn active(domain: Option<u16>) {
        ACTIVE[hart()].store(domain.map_or(0, |d| d as usize + 1), Ordering::Relaxed);
    }

    /// This hart's domain's regions as they are now, or none if it's gone, which also forgets it.
    pub fn now(out: &mut [Region; MAX_REGIONS]) -> Option<usize> {
        let hart = hart();
        let domain = ACTIVE[hart].load(Ordering::Relaxed).checked_sub(1)?;
        let domain = &DOMAINS_NOW[domain];
        let count = domain.count.load(Ordering::Acquire);
        if count == 0 {
            ACTIVE[hart].store(0, Ordering::Relaxed);
            return None;
        }
        for (region, slot) in out.iter_mut().zip(&domain.regions).take(count) {
            let start = slot[0].load(Ordering::Relaxed);
            let end = slot[1].load(Ordering::Relaxed);
            let access = match end & 3 {
                0 => Access::ReadExecute,
                1 => Access::ReadOnly,
                _ => Access::ReadWrite,
            };
            *region = Region::new(start, (end & !3) - start, access);
        }
        Some(count)
    }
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
        // The null pointer's entry first: locked, its address can't be set after.
        guard_null();
        write_cfg(&[0; CFG_BYTES]);
    }

    fn init_secondary() {
        guard_null();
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
        if used > MAX_REGIONS {
            return Err(MemError::TooManyRegions);
        }
        #[cfg(all(CONFIG_SMP, CONFIG_USERSPACE))]
        published::set(_domain, regions);
        Ok(())
    }

    fn destroy_domain(_domain: u16) {
        #[cfg(all(CONFIG_SMP, CONFIG_USERSPACE))]
        published::set(_domain, &[]);
    }

    fn activate(_domain: u16, regions: &[Region]) {
        #[cfg(all(CONFIG_SMP, CONFIG_USERSPACE))]
        published::active(Some(_domain));
        load(regions);
    }

    fn deactivate() {
        #[cfg(all(CONFIG_SMP, CONFIG_USERSPACE))]
        published::active(None);
        unload();
    }

    #[cfg(all(CONFIG_SMP, CONFIG_USERSPACE))]
    fn reload() {
        let mut regions = [Region::new(0, 0, Access::ReadOnly); MAX_REGIONS];
        match published::now(&mut regions) {
            Some(count) => load(&regions[..count]),
            None => unload(),
        }
    }

    /// Machine mode can run anything, and PMP can't take that away without locking entries.
    fn set_kernel_executable(_start: usize, _size: usize, _executable: bool) -> Result<(), MemError> {
        Ok(())
    }

    #[cfg(CONFIG_PMP_STACK_GUARD)]
    const STACK_GUARD_SIZE: usize = GUARD_SIZE;

    #[cfg(CONFIG_PMP_STACK_GUARD)]
    fn set_stack_guard(start: usize) {
        // SAFETY: machine mode's own loads and stores stop being held to anything, the first two
        // entries go off, and the stack this runs on isn't the one about to be guarded.
        unsafe {
            asm!(
                "csrc mstatus, {mprv}",
                "csrc pmpcfg0, {bits}",
                mprv = in(reg) MSTATUS_MPRV,
                bits = in(reg) GUARD_CFG_BITS,
            )
        };
        if start == 0 {
            // The domain's own, for a user thread.
            let low = &DOMAIN_LOW[here()];
            GUARD_ON[here()].store(false, Relaxed);
            write_addr(BASE, low[0].load(Relaxed));
            write_addr(BASE + 1, low[1].load(Relaxed));
            // SAFETY: as the domain had them, for user mode.
            unsafe { asm!("csrs pmpcfg0, {}", in(reg) low[2].load(Relaxed) << (8 * BASE)) };
            return;
        }
        debug_assert!(start.is_multiple_of(GUARD_SIZE));
        GUARD_ON[here()].store(true, Relaxed);
        let guard_cfg = (usize::from(CFG_NAPOT) | usize::from(CFG_NAPOT | CFG_R | CFG_W | CFG_X) << 8) << (8 * BASE);
        // A naturally aligned power of two is its start with the low bits set, but for the one
        // above them, the size: so says NAPOT. All ones is all of memory.
        write_addr(BASE, (start | (GUARD_SIZE / 2 - 1)) >> 2);
        write_addr(BASE + 1, usize::MAX);
        // SAFETY: the guard is only over the bottom of the stack of the thread about to run, and
        // every other access is allowed, so nothing here or after can be refused but that. MPP
        // stays as it's set here until a trap, whose handler doesn't run under it, and whose `mret`
        // back to this mode sets it to user mode again.
        unsafe {
            asm!(
                "csrs pmpcfg0, {cfg}",
                "csrc mstatus, {mpp}",
                "csrs mstatus, {mprv}",
                cfg = in(reg) guard_cfg,
                mpp = in(reg) MSTATUS_MPP,
                mprv = in(reg) MSTATUS_MPRV,
            )
        };
    }
}

/// With NULL_POINTER_EXCEPTION_DETECTION_PMP, locks entry 0 over the bottom of memory with no access, for
/// machine mode too: a naturally aligned power of two from 0. Once locked it stays until reset, and each
/// write of the configuration keeps it.
fn guard_null() {
    #[cfg(CONFIG_NULL_POINTER_EXCEPTION_DETECTION_PMP)]
    {
        const SIZE: usize = hermes_config::NULL_POINTER_EXCEPTION_REGION_SIZE;
        const {
            assert!(
                SIZE.is_power_of_two() && SIZE >= 8,
                "NULL_POINTER_EXCEPTION_REGION_SIZE is a power of two, 8 or more"
            )
        };
        write_addr(0, (SIZE / 2 - 1) >> 2);
        // SAFETY: denies every access to the bottom of memory, where nothing of the image is.
        unsafe { asm!("csrs pmpcfg0, {}", in(reg) usize::from(NULL_CFG)) };
    }
}
