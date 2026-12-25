//! ARMv7-A MMU: short-descriptor tables, which every such CPU has. 1 MiB sections where a range
//! allows, and 4 KiB pages everywhere else. The boot code's coarse map only has to last until this
//! replaces it. See `kcore::short_descriptor`.

use super::mmu::{self, MmuHardware, TableKind};
use super::{MemError, MemProtect, Region};
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use hermes_dt::chosen::{memprot as node, sram};
#[cfg(CONFIG_MM)]
use hermes_kcore::pagetable::{Attr, PageTables, Track};
use hermes_kcore::short_descriptor::{ROOT_SIZE, Root, ShortPool, TABLE_SIZE, Table};

const TABLES: usize = hermes_config::MMU_TABLE_POOL as usize;
#[cfg(CONFIG_USERSPACE)]
const DOMAINS: usize = hermes_config::MAX_DOMAINS as usize;
#[cfg(not(CONFIG_USERSPACE))]
const DOMAINS: usize = 0;
/// One for each domain, and the kernel's, and the one being built when a map is replaced. Then the roots
/// of windows, which take a root's whole 16 KiB, for the sake of a few of its entries.
#[cfg(not(CONFIG_MM))]
const ROOTS: usize = DOMAINS + 2;
#[cfg(CONFIG_MM)]
const ROOTS: usize = DOMAINS + 2 + DOMAINS + 1;

struct Storage<T>(UnsafeCell<T>);

// SAFETY: as in `mmu`: the kernel only calls the driver with interrupts masked, on the single CPU.
unsafe impl<T> Sync for Storage<T> {}

static ROOT_TABLES: Storage<[Root; ROOTS]> = Storage(UnsafeCell::new([Root::empty(); ROOTS]));
static ROOT_OWNERS: Storage<[u16; ROOTS]> = Storage(UnsafeCell::new([0; ROOTS]));
static LOWER_TABLES: Storage<[Table; TABLES]> = Storage(UnsafeCell::new([Table::empty(); TABLES]));

/// Tables may have been written that the hardware hasn't seen yet. True from a driver's entry point
/// making a pool until it's done with it, so that activating a domain doesn't pay for this.
static TABLES_WRITTEN: AtomicBool = AtomicBool::new(false);

/// The hardware walks tables without looking in the caches, which is the one way to be sure of it on
/// each of these CPUs, whose walks differ in what they can see. So what's written has to reach memory
/// before the hardware is pointed at it, and before an entry point returns.
fn clean_tables() {
    if !TABLES_WRITTEN.load(Ordering::Relaxed) {
        return;
    }
    let ctr: u32;
    // SAFETY: reads CTR.
    unsafe { asm!("mrc p15, 0, {}, c0, c0, 1", out(reg) ctr, options(nomem, nostack)) };
    let line = 4usize << (ctr >> 16 & 0xf);
    for (start, size) in [
        (ROOT_TABLES.0.get() as usize, ROOTS * ROOT_SIZE),
        (LOWER_TABLES.0.get() as usize, TABLES * TABLE_SIZE),
    ] {
        for at in (start..start + size).step_by(line) {
            // SAFETY: DCCMVAC: writes back a line of these tables, changing nothing this CPU sees.
            unsafe { asm!("mcr p15, 0, {}, c7, c10, 1", in(reg) at, options(nostack)) };
        }
    }
    // SAFETY: only orders the above.
    unsafe { asm!("dsb", options(nostack)) };
}

/// An entry point that wrote tables is done.
fn tables_finished() {
    clean_tables();
    TABLES_WRITTEN.store(false, Ordering::Relaxed);
}

pub struct ShortDescriptor;

impl TableKind for ShortDescriptor {
    type Pool<'a> = ShortPool<'a>;

    fn pool(owners: &mut [u16]) -> ShortPool<'_> {
        TABLES_WRITTEN.store(true, Ordering::Relaxed);
        // SAFETY: as on `Storage`; the driver's entry points each make one pool, once, and the MMU
        // only ever reads the tables.
        let (roots, root_owners, tables) = unsafe {
            (
                &mut *ROOT_TABLES.0.get(),
                &mut *ROOT_OWNERS.0.get(),
                &mut *LOWER_TABLES.0.get(),
            )
        };
        let tables_base = tables.as_ptr() as u64;
        ShortPool::new(roots, root_owners, tables, owners, tables_base)
    }

    fn root_phys(root: usize) -> u64 {
        ShortPool::root_phys(ROOT_TABLES.0.get() as u64, root)
    }

    #[cfg(CONFIG_MM)]
    fn root_entry_size() -> usize {
        <ShortPool as PageTables>::root_entry_size()
    }

    #[cfg(CONFIG_MM)]
    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64 {
        <ShortPool as PageTables>::page_entry(phys, attr, track)
    }

    #[cfg(CONFIG_MM)]
    fn page_track(entry: u64) -> Track {
        <ShortPool as PageTables>::page_track(entry)
    }

    #[cfg(CONFIG_MM)]
    fn page_phys(entry: u64) -> u64 {
        <ShortPool as PageTables>::page_phys(entry)
    }
}

pub struct Mmu;

impl MmuHardware for Mmu {
    type Format = ShortDescriptor;

    /// What's left out faults, including null, so what's in here is all the kernel can reach.
    const DEVICES: &'static [(usize, usize)] =
        &[(node::REG_ADDR, node::REG_SIZE), (node::REG_ADDR_1, node::REG_SIZE_1)];
    const RAM: (usize, usize) = (sram::REG_ADDR, sram::REG_SIZE);

    fn set_root(root: u64) {
        clean_tables();
        // SAFETY: every root the kernel makes maps the kernel at the same addresses, so this code
        // keeps running through the switch. All of the bits below the address are zero, which says
        // to walk tables in uncached memory: see `clean_tables`. Nothing uses ASIDs, so everything
        // the old map put in the TLB goes.
        unsafe {
            asm!(
                "dsb",
                "mcr p15, 0, {}, c2, c0, 0",
                "isb",
                "mcr p15, 0, {zero}, c8, c7, 0",
                "mcr p15, 0, {zero}, c7, c5, 6",
                "dsb",
                "isb",
                in(reg) root as u32,
                zero = in(reg) 0u32,
                options(nostack),
            )
        };
    }

    /// Everything but what a small page allows (XN, AP[1:0] and AP[2]) and whether it's an entry at
    /// all, which is how one that's not been used says so: as for ARMv8-A's.
    #[cfg(CONFIG_MM)]
    const BREAK_TO_CHANGE: u64 = !(0b11 | 0b11 << 4 | 1 << 9);

    /// The walk doesn't look in the caches, so what it's to see has to be in memory first.
    #[cfg(CONFIG_MM)]
    fn tables_written(phys: u64, len: usize) {
        let ctr: u32;
        // SAFETY: reads CTR.
        unsafe { asm!("mrc p15, 0, {}, c0, c0, 1", out(reg) ctr, options(nomem, nostack)) };
        let line = 4usize << (ctr >> 16 & 0xf);
        let start = phys as usize & !(line - 1);
        for at in (start..phys as usize + len).step_by(line) {
            // SAFETY: DCCMVAC: writes back a line of these tables, changing nothing this CPU sees.
            unsafe { asm!("mcr p15, 0, {}, c7, c10, 1", in(reg) at, options(nostack)) };
        }
        // SAFETY: only orders the above.
        unsafe { asm!("dsb", options(nostack)) };
    }

    /// TLBIMVA, for any ASID being only the one, and BPIALL, as the branch predictor keeps addresses.
    #[cfg(CONFIG_MM)]
    fn invalidate_page(addr: usize) {
        // SAFETY: changes nothing but what the TLB and predictor hold.
        unsafe {
            asm!(
                "dsb",
                "mcr p15, 0, {}, c8, c7, 1",
                "mcr p15, 0, {zero}, c7, c5, 6",
                "dsb",
                "isb",
                in(reg) addr & !0xfff,
                zero = in(reg) 0u32,
                options(nostack),
            )
        };
    }

    /// The same, by TLBIMVAIS and BPIALLIS, which are broadcast to every CPU, on those that can have several.
    #[cfg(all(CONFIG_MM, CONFIG_SMP))]
    fn invalidate_page_everywhere(addr: usize) {
        // SAFETY: changes nothing but what TLBs and predictors hold.
        unsafe {
            asm!(
                "dsb",
                "mcr p15, 0, {}, c8, c3, 1",
                "mcr p15, 0, {zero}, c7, c1, 6",
                "dsb",
                "isb",
                in(reg) addr & !0xfff,
                zero = in(reg) 0u32,
                options(nostack),
            )
        };
    }

    #[cfg(CONFIG_MM)]
    fn entries_told() {
        TABLES_WRITTEN.store(false, Ordering::Relaxed);
    }

    #[cfg(CONFIG_MM)]
    fn tables_changed() {
        tables_finished();
    }
}

impl MemProtect for Mmu {
    fn init() {
        mmu::init::<Self>();
        tables_finished();
    }

    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        mmu::init_secondary::<Self>();
    }

    #[cfg(CONFIG_SMP)]
    fn reload() {
        mmu::reload::<Self>();
    }

    #[cfg(CONFIG_SMP)]
    fn retire() {
        mmu::retire::<Self>();
    }

    fn update_domain(domain: u16, regions: &[Region]) -> Result<(), MemError> {
        let result = mmu::update_domain::<Self>(domain, regions);
        tables_finished();
        result
    }

    fn destroy_domain(domain: u16) {
        mmu::destroy_domain::<Self>(domain);
        tables_finished();
    }

    fn activate(domain: u16, _regions: &[Region]) {
        mmu::activate::<Self>(domain);
    }

    fn deactivate() {
        mmu::deactivate::<Self>();
    }

    fn set_kernel_executable(start: usize, size: usize, executable: bool) -> Result<(), MemError> {
        let result = mmu::set_kernel_executable::<Self>(start, size, executable);
        tables_finished();
        result
    }
}
