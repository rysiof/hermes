//! What the MMU drivers share: the kernel's map, and one map per domain made from it.

use super::{Access, MemError, Region};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(CONFIG_MM)]
use hermes_kcore::pagetable::Track;
use hermes_kcore::pagetable::{Attr, Format, PAGE_SIZE, PageTables, Pool, Table};

const POOL_TABLES: usize = hermes_config::MMU_TABLE_POOL as usize;
#[cfg(CONFIG_USERSPACE)]
const MAX_DOMAINS: usize = hermes_config::MAX_DOMAINS as usize;
#[cfg(not(CONFIG_USERSPACE))]
const MAX_DOMAINS: usize = 0;
#[cfg(CONFIG_USERSPACE)]
const MAX_REGIONS: usize = hermes_config::DOMAIN_MAX_REGIONS as usize;
#[cfg(not(CONFIG_USERSPACE))]
const MAX_REGIONS: usize = 1;

/// How many pieces of loaded code the kernel can run at once.
const MAX_KERNEL_CODE: usize = 8;

const CPUS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;

// Owners of tables. Domains take the numbers after these.
const OWNER_KERNEL: u16 = 1;
const OWNER_SPARE: u16 = 2;
/// Tables no map in force uses any more, but that another CPU may still be on until it's been told:
/// see [`retire`].
const OWNER_RETIRED: u16 = 3;
const FIRST_DOMAIN_OWNER: u16 = 4;
/// The kernel's window, and then a domain's, in owners that last through any rebuild of their maps.
#[cfg(any(CONFIG_MM, CONFIG_RISCV_S_MODE))]
const OWNER_KERNEL_WINDOW: u16 = FIRST_DOMAIN_OWNER + MAX_DOMAINS as u16;
#[cfg(any(CONFIG_MM, CONFIG_RISCV_S_MODE))]
const FIRST_WINDOW_OWNER: u16 = OWNER_KERNEL_WINDOW + 1;
/// A domain's view for the kernel to run on, where there has to be one, and one being replaced.
#[cfg(CONFIG_RISCV_S_MODE)]
const FIRST_VIEW_OWNER: u16 = FIRST_WINDOW_OWNER + MAX_DOMAINS as u16;
#[cfg(CONFIG_RISCV_S_MODE)]
const OWNER_SPARE_VIEW: u16 = FIRST_VIEW_OWNER + MAX_DOMAINS as u16;

/// Where a kind of page table lives. Tables of the usual shape, those of a [`Format`], are in a pool
/// here; a format of another shape brings its own.
pub trait TableKind {
    type Pool<'a>: PageTables
    where
        Self: 'a;
    fn pool(owners: &mut [u16]) -> Self::Pool<'_>;
    /// The address to hand the hardware for a root, as made by `pool`.
    fn root_phys(root: usize) -> u64;
    /// What windows are made of: see `PageTables`.
    #[cfg(CONFIG_MM)]
    fn root_entry_size() -> usize;
    #[cfg(CONFIG_MM)]
    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64;
    #[cfg(CONFIG_MM)]
    fn page_track(entry: u64) -> Track;
    #[cfg(CONFIG_MM)]
    fn page_phys(entry: u64) -> u64;
}

impl<F: Format> TableKind for F {
    type Pool<'a>
        = Pool<'a, F>
    where
        F: 'a;

    fn pool(owners: &mut [u16]) -> Pool<'_, F> {
        let tables = tables();
        let base = tables.as_ptr() as u64;
        Pool::new(tables, owners, base)
    }

    fn root_phys(root: usize) -> u64 {
        // Only the address, as a pool can have the reference to them.
        TABLES.0.get() as u64 + (root * PAGE_SIZE) as u64
    }

    #[cfg(CONFIG_MM)]
    fn root_entry_size() -> usize {
        1usize << F::shift(0)
    }

    #[cfg(CONFIG_MM)]
    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64 {
        F::page_entry(phys, attr, track)
    }

    #[cfg(CONFIG_MM)]
    fn page_track(entry: u64) -> Track {
        F::page_track(entry)
    }

    #[cfg(CONFIG_MM)]
    fn page_phys(entry: u64) -> u64 {
        F::page_phys(entry)
    }
}

/// A CPU's way of using page tables.
pub trait MmuHardware {
    type Format: TableKind;
    /// The kernel's memory-mapped devices, as a range of whole pages.
    const DEVICES: &'static [(usize, usize)];
    /// All the RAM there is. Everything in it that's not otherwise spoken for is kernel data.
    const RAM: (usize, usize);
    /// RAM besides, that's the kernel's data too: where a bootloader loads an image, if it's one.
    const EXTRA_RAM: &'static [(usize, usize)] = &[];
    /// Starts using the table at `root`, discarding whatever was cached from the last one.
    fn set_root(root: u64);

    /// Where user mode's map is, for hardware where the kernel can't run on it: see `FIRST_VIEW_OWNER`.
    #[cfg(CONFIG_RISCV_S_MODE)]
    fn set_user_root(root: u64);
    /// The code that runs on the way into and out of the kernel, on user mode's map, as a range of
    /// whole pages, where user mode can't reach it.
    #[cfg(CONFIG_RISCV_S_MODE)]
    fn trap_code() -> (usize, usize);

    /// Where the window starts. It must be on a boundary of a root's entries, with nothing else in
    /// them: see `CONFIG_MM_VIRT_BASE`.
    #[cfg(CONFIG_MM)]
    const WINDOW_START: usize = hermes_config::MM_VIRT_BASE;
    /// The bits of a page's entry that can only change by way of no entry at all, with all trace of the
    /// old one gone before the new one's there: Arm's break-before-make, which is for where an entry
    /// maps to and what kind of memory that is, but not for what it allows or says of its use. The rest
    /// change in place.
    #[cfg(CONFIG_MM)]
    const BREAK_TO_CHANGE: u64 = 0;
    /// Whether a TLB may remember that nothing was mapped at an address, as the architecture has it. If so a
    /// new entry has to be told to each CPU before it can count on it, as `invalidate_page` does on the one
    /// that wrote it.
    #[cfg(CONFIG_MM)]
    const REMEMBERS_ABSENT: bool = false;
    /// Tables were written, and any table or leaf written later must be seen after these.
    #[cfg(CONFIG_MM)]
    fn tables_written(_phys: u64, _len: usize) {}
    /// All the TLB knows of the page at `addr` has to go, now and with all barriers needed so the next
    /// instruction sees that. It also covers any change just made to its entry.
    #[cfg(CONFIG_MM)]
    fn invalidate_page(addr: usize);
    /// As `invalidate_page`, on every CPU, tables that led to it and all, for an entry taken away only so
    /// that its replacement can go in: see `BREAK_TO_CHANGE`. The kernel's shootdown comes too late for it.
    #[cfg(CONFIG_MM)]
    fn invalidate_page_everywhere(addr: usize) {
        Self::invalidate_page(addr);
    }
    /// As `invalidate_page`, when the tables that led to it may have changed as well.
    #[cfg(CONFIG_MM)]
    fn invalidate_walks(addr: usize) {
        Self::invalidate_page(addr);
    }
    /// A driver's entry point that used a pool, which told it only what `tables_written` says.
    #[cfg(CONFIG_MM)]
    fn entries_told() {}
    /// One that made bigger changes.
    #[cfg(CONFIG_MM)]
    fn tables_changed() {}
}

struct Pools(UnsafeCell<PoolStorage>);

// SAFETY: the kernel only calls the driver with interrupts masked and its lock held, so on one CPU at a
// time. What other CPUs read without the lock is apart, in `PUBLISHED`.
unsafe impl Sync for Pools {}

/// The tables themselves, apart from the bookkeeping. They're zero, and in a static of their own
/// that's what puts half a megabyte in `.bss`, where otherwise `Option`'s undefined bytes next to
/// them would make the whole of it `.data`, and so part of the image.
struct Tables(UnsafeCell<[Table; POOL_TABLES]>);

// SAFETY: as for `Pools`.
unsafe impl Sync for Tables {}

static TABLES: Tables = Tables(UnsafeCell::new([Table::empty(); POOL_TABLES]));

struct PoolStorage {
    owners: [u16; POOL_TABLES],
    kernel_root: usize,
    domain_roots: [Option<usize>; MAX_DOMAINS],
    domain_regions: [[Option<Region>; MAX_REGIONS]; MAX_DOMAINS],
    kernel_code: [Option<(usize, usize)>; MAX_KERNEL_CODE],
    /// The roots no hardware's pointed at, that the windows' tables hang from.
    #[cfg(CONFIG_MM)]
    kernel_window: usize,
    #[cfg(CONFIG_MM)]
    domain_windows: [Option<usize>; MAX_DOMAINS],
    /// What the kernel runs on in each domain, where that can't be what user mode does.
    #[cfg(CONFIG_RISCV_S_MODE)]
    domain_views: [Option<usize>; MAX_DOMAINS],
}

static POOLS: Pools = Pools(UnsafeCell::new(PoolStorage {
    owners: [0; POOL_TABLES],
    kernel_root: 0,
    domain_roots: [None; MAX_DOMAINS],
    domain_regions: [[None; MAX_REGIONS]; MAX_DOMAINS],
    kernel_code: [None; MAX_KERNEL_CODE],
    #[cfg(CONFIG_MM)]
    kernel_window: 0,
    #[cfg(CONFIG_MM)]
    domain_windows: [None; MAX_DOMAINS],
    #[cfg(CONFIG_RISCV_S_MODE)]
    domain_views: [None; MAX_DOMAINS],
}));

/// What a CPU needs to get onto the maps in force, kept where any CPU can read it without the kernel's
/// lock, from an interrupt that the CPU holding the lock is waiting for: see [`reload`]. Roots are their
/// table's number plus one, so zero is none, and so is each CPU's domain. That is written only by its
/// own CPU, in `activate` and `deactivate`, or by `reload`.
struct Published {
    kernel: AtomicUsize,
    domains: [AtomicUsize; MAX_DOMAINS],
    active: [AtomicUsize; CPUS],
}

static PUBLISHED: Published = Published {
    kernel: AtomicUsize::new(0),
    domains: [const { AtomicUsize::new(0) }; MAX_DOMAINS],
    active: [const { AtomicUsize::new(0) }; CPUS],
};

fn this_cpu() -> usize {
    use hermes_arch_api::Arch;
    hermes_arch::Cpu::cpu_id()
}

/// The domain whose map this CPU is on, if any.
fn active() -> Option<usize> {
    PUBLISHED.active[this_cpu()].load(Ordering::Relaxed).checked_sub(1)
}

fn set_active(domain: Option<usize>) {
    PUBLISHED.active[this_cpu()].store(domain.map_or(0, |d| d + 1), Ordering::Relaxed);
}

fn publish_kernel(root: usize) {
    PUBLISHED.kernel.store(root + 1, Ordering::Release);
}

fn publish_domain(domain: usize, root: Option<usize>) {
    PUBLISHED.domains[domain].store(root.map_or(0, |r| r + 1), Ordering::Release);
}

/// Tables an old map was made of. With several CPUs another may still be on them, so they're kept until
/// [`retire`], after the kernel has had every CPU [`reload`]. With one, nothing is on them by now.
fn discard(pool: &mut impl PageTables, owner: u16) {
    if CPUS > 1 {
        pool.rename_owner(owner, OWNER_RETIRED);
    } else {
        pool.free_owner(owner);
    }
}

fn tables() -> &'static mut [Table] {
    // SAFETY: as for `storage`: each entry point makes one pool, whose this is. The MMUs read these too, and
    // on some hardware set bits in a window's entries, but not through a reference, and not in one step
    // with anything here: an entry they may be writing to is read whole, as any aligned word is, and only
    // replaced as `TableSink::exchange` and `TableSink::compare_exchange` say.
    unsafe { &mut *TABLES.0.get() }
}

fn storage() -> &'static mut PoolStorage {
    // SAFETY: as on the Sync impl. Each driver entry point takes this once, and none of it is the
    // hardware's, so there's no other access while it's in use.
    unsafe { &mut *POOLS.0.get() }
}

fn domain_owner(domain: usize) -> u16 {
    FIRST_DOMAIN_OWNER + domain as u16
}

fn user_attr(access: Access) -> Attr {
    match access {
        Access::ReadExecute => Attr::UserCode,
        Access::ReadOnly => Attr::UserReadOnly,
        Access::ReadWrite => Attr::UserData,
    }
}

fn image_layout() -> [(usize, usize, Attr); 2] {
    unsafe extern "C" {
        // Only the addresses matter, so the type is an opaque placeholder.
        static __text_start: u8;
        static __text_end: u8;
        static __rodata_end: u8;
    }
    let text = &raw const __text_start as usize;
    let text_end = &raw const __text_end as usize;
    let rodata_end = &raw const __rodata_end as usize;
    [
        (text, text_end - text, Attr::KernelCode),
        (text_end, rodata_end - text_end, Attr::KernelReadOnly),
    ]
}

fn build_kernel<H: MmuHardware>(
    pool: &mut impl PageTables,
    owner: u16,
    code: &[Option<(usize, usize)>],
    #[cfg(CONFIG_MM)] kernel_window: usize,
) -> Result<usize, MemError> {
    let root = pool.new_root(owner).map_err(|_| MemError::OutOfTables)?;
    let mut map = |start, size, attr| {
        pool.map(root, owner, start, size, attr)
            .map_err(|_| MemError::OutOfTables)
    };
    for &(start, size) in H::DEVICES {
        map(start, size, Attr::KernelDevice)?;
    }
    map(H::RAM.0, H::RAM.1, Attr::KernelData)?;
    for &(start, size) in H::EXTRA_RAM {
        map(start, size, Attr::KernelData)?;
    }
    for (start, size, attr) in image_layout() {
        map(start, size, attr)?;
    }
    for (start, size) in code.iter().flatten() {
        map(*start, *size, Attr::KernelCode)?;
    }
    #[cfg(CONFIG_MM)]
    pool.share_window(
        kernel_window,
        root,
        H::WINDOW_START,
        window::kernel_size(),
        &mut |phys, len| H::tables_written(phys, len),
    );
    Ok(root)
}

fn build_domain<H: MmuHardware>(
    pool: &mut impl PageTables,
    kernel_root: usize,
    owner: u16,
    regions: impl Iterator<Item = Region>,
) -> Result<usize, MemError> {
    let root = pool.clone_root(kernel_root, owner).map_err(|_| MemError::OutOfTables)?;
    for region in regions {
        // What's in a window has its own entries, there all along.
        #[cfg(CONFIG_MM)]
        if region.start >= H::WINDOW_START {
            continue;
        }
        pool.map(root, owner, region.start, region.size, user_attr(region.access))
            .map_err(|_| MemError::OutOfTables)?;
    }
    // In the middle of the image, so after it: what a trap has to run on arrival.
    #[cfg(CONFIG_RISCV_S_MODE)]
    {
        let (start, size) = H::trap_code();
        pool.map(root, owner, start, size, Attr::KernelCode)
            .map_err(|_| MemError::OutOfTables)?;
    }
    Ok(root)
}

/// Gives a domain's maps their window, once it has one.
#[cfg(CONFIG_MM)]
fn install_window<H: MmuHardware>(pool: &mut impl PageTables, window: Option<usize>, root: usize) {
    if let Some(window) = window {
        pool.share_window(
            window,
            root,
            window::user_start::<H>(),
            window::user_size(),
            &mut |phys, len| H::tables_written(phys, len),
        );
    }
}

/// Builds the kernel's map and starts using it.
pub fn init<H: MmuHardware>() {
    let s = storage();
    let mut pool = H::Format::pool(&mut s.owners);
    #[cfg(CONFIG_MM)]
    {
        let window = pool
            .new_root(OWNER_KERNEL_WINDOW)
            .expect("CONFIG_MMU_TABLE_POOL is too small for the kernel");
        pool.prepare_window(
            window,
            OWNER_KERNEL_WINDOW,
            H::WINDOW_START,
            window::kernel_size(),
            &mut |phys, len| H::tables_written(phys, len),
        )
        .expect("CONFIG_MMU_TABLE_POOL is too small for the kernel's window");
        s.kernel_window = window;
    }
    let root = build_kernel::<H>(
        &mut pool,
        OWNER_KERNEL,
        &[],
        #[cfg(CONFIG_MM)]
        s.kernel_window,
    )
    .expect("CONFIG_MMU_TABLE_POOL is too small for the kernel");
    s.kernel_root = root;
    publish_kernel(root);
    H::set_root(H::Format::root_phys(root));
}

/// Has this CPU use the map the first CPU built, rather than the map it came up on.
#[cfg(CONFIG_SMP)]
pub fn init_secondary<H: MmuHardware>() {
    H::set_root(H::Format::root_phys(storage().kernel_root));
}

/// On a CPU other than the one holding the kernel's lock, which has just changed the maps and is waiting
/// for this: gets this CPU onto the map now in force for the domain it was in, or onto the kernel's if
/// that's gone, and so off any table about to be reused. Reads nothing but what's published. Changing
/// the root discards the TLB, as nothing here uses ASIDs, so that's the shootdown as well.
#[cfg(CONFIG_SMP)]
pub fn reload<H: MmuHardware>() {
    let cpu = this_cpu();
    let mut root = PUBLISHED.kernel.load(Ordering::Acquire);
    if let Some(domain) = PUBLISHED.active[cpu].load(Ordering::Relaxed).checked_sub(1) {
        match PUBLISHED.domains[domain].load(Ordering::Acquire) {
            0 => PUBLISHED.active[cpu].store(0, Ordering::Relaxed),
            mapped => root = mapped,
        }
    }
    H::set_root(H::Format::root_phys(root - 1));
}

/// Frees what [`discard`] kept, once no CPU can be on it.
#[cfg(CONFIG_SMP)]
pub fn retire<H: MmuHardware>() {
    let s = storage();
    H::Format::pool(&mut s.owners).free_owner(OWNER_RETIRED);
}

/// Replaces a domain's map. The old one survives if the new one doesn't fit.
pub fn update_domain<H: MmuHardware>(domain: u16, regions: &[Region]) -> Result<(), MemError> {
    let domain = domain as usize;
    let s = storage();
    if regions.len() > MAX_REGIONS {
        return Err(MemError::TooManyRegions);
    }
    let kernel_root = s.kernel_root;
    let mut pool = H::Format::pool(&mut s.owners);
    let root = match build_domain::<H>(&mut pool, kernel_root, OWNER_SPARE, regions.iter().copied()) {
        Ok(root) => root,
        Err(error) => {
            pool.free_owner(OWNER_SPARE);
            return Err(error);
        }
    };
    #[cfg(CONFIG_RISCV_S_MODE)]
    let view = match pool.clone_root(kernel_root, OWNER_SPARE_VIEW) {
        Ok(view) => view,
        Err(_) => {
            pool.free_owner(OWNER_SPARE);
            return Err(MemError::OutOfTables);
        }
    };
    #[cfg(CONFIG_MM)]
    {
        install_window::<H>(&mut pool, s.domain_windows[domain], root);
        #[cfg(CONFIG_RISCV_S_MODE)]
        install_window::<H>(&mut pool, s.domain_windows[domain], view);
    }
    // The hardware mustn't be left on tables about to be reused. Any other CPU on them is the kernel's
    // to move, before `retire`.
    if active() == Some(domain) {
        H::set_root(H::Format::root_phys(kernel_root));
        set_active(None);
    }
    discard(&mut pool, domain_owner(domain));
    pool.rename_owner(OWNER_SPARE, domain_owner(domain));
    #[cfg(CONFIG_RISCV_S_MODE)]
    {
        pool.free_owner(FIRST_VIEW_OWNER + domain as u16);
        pool.rename_owner(OWNER_SPARE_VIEW, FIRST_VIEW_OWNER + domain as u16);
        s.domain_views[domain] = Some(view);
    }
    s.domain_roots[domain] = Some(root);
    publish_domain(domain, Some(root));
    s.domain_regions[domain] = [None; MAX_REGIONS];
    for (slot, region) in s.domain_regions[domain].iter_mut().zip(regions) {
        *slot = Some(*region);
    }
    Ok(())
}

pub fn destroy_domain<H: MmuHardware>(domain: u16) {
    let domain = domain as usize;
    let s = storage();
    let kernel_root = s.kernel_root;
    let mut pool = H::Format::pool(&mut s.owners);
    if active() == Some(domain) {
        H::set_root(H::Format::root_phys(kernel_root));
        set_active(None);
    }
    discard(&mut pool, domain_owner(domain));
    #[cfg(CONFIG_MM)]
    {
        pool.free_owner(FIRST_WINDOW_OWNER + domain as u16);
        s.domain_windows[domain] = None;
    }
    #[cfg(CONFIG_RISCV_S_MODE)]
    {
        pool.free_owner(FIRST_VIEW_OWNER + domain as u16);
        s.domain_views[domain] = None;
    }
    s.domain_roots[domain] = None;
    publish_domain(domain, None);
    s.domain_regions[domain] = [None; MAX_REGIONS];
}

pub fn activate<H: MmuHardware>(domain: u16) {
    let domain = domain as usize;
    let s = storage();
    if let Some(root) = s.domain_roots[domain] {
        #[cfg(CONFIG_RISCV_S_MODE)]
        let root = {
            H::set_user_root(H::Format::root_phys(root));
            s.domain_views[domain].expect("a domain with a map has a view")
        };
        H::set_root(H::Format::root_phys(root));
        set_active(Some(domain));
    }
}

pub fn deactivate<H: MmuHardware>() {
    let s = storage();
    H::set_root(H::Format::root_phys(s.kernel_root));
    set_active(None);
}

/// Changes what the kernel may run. This needs a new kernel map, and domains share parts of
/// the old one, so all of them are rebuilt on it, with none of those tables in use meanwhile.
// With no user mode, there are no domains to go through.
#[allow(clippy::reversed_empty_ranges)]
pub fn set_kernel_executable<H: MmuHardware>(start: usize, size: usize, executable: bool) -> Result<(), MemError> {
    let s = storage();
    let before = s.kernel_code;
    if executable {
        let slot = s
            .kernel_code
            .iter_mut()
            .find(|c| c.is_none())
            .ok_or(MemError::TooManyRegions)?;
        *slot = Some((start, size));
    } else if let Some(slot) = s.kernel_code.iter_mut().find(|c| **c == Some((start, size))) {
        *slot = None;
    }

    let code = s.kernel_code;
    let mut pool = H::Format::pool(&mut s.owners);
    let new_root = match build_kernel::<H>(
        &mut pool,
        OWNER_SPARE,
        &code,
        #[cfg(CONFIG_MM)]
        s.kernel_window,
    ) {
        Ok(root) => root,
        Err(error) => {
            pool.free_owner(OWNER_SPARE);
            s.kernel_code = before;
            return Err(error);
        }
    };
    // Off every old table, then the old tables go, then the new owners get their names. With several
    // CPUs the others are still on old tables, so those stay while the new ones are built beside them,
    // and the pool needs room for both.
    H::set_root(H::Format::root_phys(new_root));
    discard(&mut pool, OWNER_KERNEL);
    for domain in 0..MAX_DOMAINS {
        discard(&mut pool, domain_owner(domain));
        #[cfg(CONFIG_RISCV_S_MODE)]
        pool.free_owner(FIRST_VIEW_OWNER + domain as u16);
    }
    pool.rename_owner(OWNER_SPARE, OWNER_KERNEL);
    s.kernel_root = new_root;
    publish_kernel(new_root);
    for domain in 0..MAX_DOMAINS {
        if s.domain_roots[domain].is_some() {
            let regions = s.domain_regions[domain];
            let root = build_domain::<H>(
                &mut pool,
                new_root,
                domain_owner(domain),
                regions.iter().flatten().copied(),
            )
            // It fitted before, and the kernel's new map differs by at most one split.
            .expect("CONFIG_MMU_TABLE_POOL is too small to rebuild the domains");
            s.domain_roots[domain] = Some(root);
            publish_domain(domain, Some(root));
            #[cfg(CONFIG_MM)]
            install_window::<H>(&mut pool, s.domain_windows[domain], root);
            #[cfg(CONFIG_RISCV_S_MODE)]
            {
                let view = pool
                    .clone_root(new_root, FIRST_VIEW_OWNER + domain as u16)
                    .expect("CONFIG_MMU_TABLE_POOL is too small to rebuild the domains");
                #[cfg(CONFIG_MM)]
                install_window::<H>(&mut pool, s.domain_windows[domain], view);
                s.domain_views[domain] = Some(view);
            }
        }
    }
    if let Some(domain) = active() {
        activate::<H>(domain as u16);
    }
    Ok(())
}

/// The window for `hermes::mm`: a stretch of addresses no identity map reaches, with its own
/// tables. All of a window's tables stay as they are through anything that happens to a root.
#[cfg(CONFIG_MM)]
pub mod window {
    use super::*;
    use hermes_kcore::vmem::Space;

    pub use hermes_kcore::pagetable::Track;

    /// How much the kernel's part of the window covers.
    pub const fn kernel_size() -> usize {
        hermes_config::MM_VIRT_PAGES as usize * PAGE_SIZE
    }

    /// How much a domain's part of the window covers.
    pub const fn user_size() -> usize {
        hermes_config::MM_USER_VIRT_PAGES as usize * PAGE_SIZE
    }

    /// Where a domain's part of the window starts, on the next boundary of a root's entries, as all
    /// of a domain's tables are its own and all of the kernel's shared.
    pub fn user_start<H: MmuHardware>() -> usize {
        (H::WINDOW_START + kernel_size()).next_multiple_of(root_entry::<H>())
    }

    fn root_entry<H: MmuHardware>() -> usize {
        H::Format::root_entry_size()
    }

    /// One page's entry, in a form that doesn't depend on the hardware.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Entry {
        pub phys: u64,
        pub track: Track,
    }

    /// What `hermes::mm` needs of the MMU. All of it with interrupts masked, as for everything here.
    pub trait PageMapper {
        /// `MmuHardware::REMEMBERS_ABSENT`: a page mapped where nothing was may go on faulting on the other
        /// CPUs, until the kernel has them forget.
        const REMEMBERS_ABSENT: bool;
        /// The kernel's addresses, then a domain's.
        fn window() -> (usize, usize);
        /// Makes `space` ready to have entries in it.
        fn prepare_space(space: Space) -> Result<(), MemError>;
        /// Maps a page where nothing is mapped.
        fn map_page(space: Space, addr: usize, phys: u64, attr: Attr, track: Track) -> Result<(), MemError>;
        /// Takes a page's mapping away, and all trace of it from this CPU's TLB, before returning what its
        /// entry said in its last moment. With several CPUs the others' TLBs still have it, until the
        /// kernel has them forget, and until then it can still be written through one of them, if it
        /// had been already: the entry said so.
        fn unmap_page(space: Space, addr: usize) -> Option<Entry>;
        /// What an entry says now. With several CPUs that's a moment's truth, as another's MMU may be
        /// about to note an access in it.
        fn read_page(space: Space, addr: usize) -> Option<Entry>;
        /// Changes an entry that's there, to what `track` makes of what it said in its last moment, and
        /// returns that. The entry is there throughout, as the one or as the other: a CPU that walks the
        /// tables meanwhile, as one reading the page may, never finds nothing. With several CPUs nothing
        /// another's MMU notes in the entry is lost either, as the change only goes in over what `track`
        /// was asked about, which is why it can be asked more than once; and the others' TLBs keep the
        /// old one until the kernel has them forget. The one exception is the hardware's: see
        /// `MmuHardware::BREAK_TO_CHANGE`, for a change of what kind of memory a page is, during which
        /// nothing else may use it.
        fn change_page(space: Space, addr: usize, attr: Attr, track: impl Fn(Track) -> Track) -> Track;
        /// Discards anything this CPU's TLB has for this page, for when it's out of date.
        fn flush_page(addr: usize);
    }

    fn page_entry<H: MmuHardware>(phys: u64, attr: Attr, track: Track) -> u64 {
        H::Format::page_entry(phys, attr, track)
    }

    fn page_track<H: MmuHardware>(entry: u64) -> Track {
        H::Format::page_track(entry)
    }

    fn page_phys<H: MmuHardware>(entry: u64) -> u64 {
        H::Format::page_phys(entry)
    }

    /// What a window's tables tell the hardware as they change, and, with several CPUs, how a page's
    /// entry is swapped for another under MMUs that may be writing to it: see `TableSink::exchange`
    /// and `TableSink::compare_exchange`.
    struct Sink<H>(core::marker::PhantomData<H>);

    impl<H: MmuHardware> Sink<H> {
        const fn new() -> Self {
            Self(core::marker::PhantomData)
        }
    }

    impl<H: MmuHardware> hermes_kcore::pagetable::TableSink for Sink<H> {
        fn written(&mut self, phys: u64, len: usize) {
            H::tables_written(phys, len);
        }

        #[cfg(CONFIG_SMP)]
        fn exchange(&mut self, entry: *mut u8, len: usize, new: u64) -> Option<u64> {
            // SAFETY: as `TableSink::exchange` says of `entry`.
            Some(unsafe { atomic::exchange(entry, len, new) })
        }

        #[cfg(CONFIG_SMP)]
        fn compare_exchange(&mut self, entry: *mut u8, len: usize, old: u64, new: u64) -> Option<Result<(), u64>> {
            // SAFETY: as `TableSink::exchange` says of `entry`.
            Some(unsafe { atomic::compare_exchange(entry, len, old, new) })
        }
    }

    /// An entry of a table, written in one step under MMUs that may be writing to it, in either of the
    /// sizes entries come in. The formats that have these keep an entry in memory as it's given, which
    /// is what this depends on: one that doesn't, as Xtensa's, has to say so where it gets several CPUs.
    #[cfg(CONFIG_SMP)]
    mod atomic {
        use core::sync::atomic::{AtomicU32, Ordering};

        /// # Safety
        /// `entry` is the pool's pointer to an entry of `len` bytes, aligned for it, in a table the
        /// pool has the only reference to, and it's the pool that's asking: so nothing else in Rust
        /// reads or writes there meanwhile. Only this CPU, holding the kernel's lock, writes entries,
        /// apart from the MMUs, which write them atomically too.
        pub(super) unsafe fn exchange(entry: *mut u8, len: usize, new: u64) -> u64 {
            match len {
                // SAFETY: as the caller promises, of four bytes.
                4 => u64::from(unsafe { AtomicU32::from_ptr(entry.cast()) }.swap(new as u32, Ordering::SeqCst)),
                // SAFETY: as the caller promises, of eight.
                #[cfg(target_has_atomic = "64")]
                8 => unsafe { core::sync::atomic::AtomicU64::from_ptr(entry.cast()) }.swap(new, Ordering::SeqCst),
                _ => unreachable!("no CPU here swaps a page table's entry of this size in one step"),
            }
        }

        /// # Safety
        /// As for `exchange`.
        pub(super) unsafe fn compare_exchange(entry: *mut u8, len: usize, old: u64, new: u64) -> Result<(), u64> {
            let order = Ordering::SeqCst;
            match len {
                // SAFETY: as the caller promises, of four bytes.
                4 => unsafe { AtomicU32::from_ptr(entry.cast()) }
                    .compare_exchange(old as u32, new as u32, order, order)
                    .map(drop)
                    .map_err(u64::from),
                // SAFETY: as the caller promises, of eight.
                #[cfg(target_has_atomic = "64")]
                8 => unsafe { core::sync::atomic::AtomicU64::from_ptr(entry.cast()) }
                    .compare_exchange(old, new, order, order)
                    .map(drop),
                _ => unreachable!("no CPU here swaps a page table's entry of this size in one step"),
            }
        }
    }

    /// The root and owner of the tables for a page in a space.
    fn where_is(s: &PoolStorage, space: Space) -> Option<(usize, u16)> {
        match space {
            Space::Kernel => Some((s.kernel_window, OWNER_KERNEL_WINDOW)),
            Space::Domain(domain) => s.domain_windows[domain as usize].map(|root| (root, FIRST_WINDOW_OWNER + domain)),
        }
    }

    impl<H: MmuHardware> PageMapper for H {
        const REMEMBERS_ABSENT: bool = <H as MmuHardware>::REMEMBERS_ABSENT;

        fn window() -> (usize, usize) {
            (H::WINDOW_START, user_start::<H>())
        }

        fn prepare_space(space: Space) -> Result<(), MemError> {
            let Space::Domain(domain) = space else {
                return Ok(());
            };
            let index = domain as usize;
            let s = storage();
            if s.domain_windows[index].is_some() {
                return Ok(());
            }
            let owner = FIRST_WINDOW_OWNER + domain;
            let (root, view) = (s.domain_roots[index], {
                #[cfg(CONFIG_RISCV_S_MODE)]
                {
                    s.domain_views[index]
                }
                #[cfg(not(CONFIG_RISCV_S_MODE))]
                {
                    None::<usize>
                }
            });
            let start = user_start::<H>();
            let mut pool = H::Format::pool(&mut s.owners);
            let mut sink = |phys, len| H::tables_written(phys, len);
            let window = pool.new_root(owner).map_err(|_| MemError::OutOfTables)?;
            if pool
                .prepare_window(window, owner, start, user_size(), &mut sink)
                .is_err()
            {
                pool.free_owner(owner);
                return Err(MemError::OutOfTables);
            }
            for map in [root, view].into_iter().flatten() {
                pool.share_window(window, map, start, user_size(), &mut sink);
            }
            H::tables_changed();
            s.domain_windows[index] = Some(window);
            Ok(())
        }

        fn map_page(space: Space, addr: usize, phys: u64, attr: Attr, track: Track) -> Result<(), MemError> {
            let s = storage();
            let (root, owner) = where_is(s, space).ok_or(MemError::OutOfTables)?;
            let mut pool = H::Format::pool(&mut s.owners);
            let mut sink = Sink::<H>::new();
            let wrote = pool.write_page(root, owner, addr, page_entry::<H>(phys, attr, track), &mut sink);
            H::entries_told();
            let wrote = wrote.map_err(|_| MemError::OutOfTables)?;
            assert_eq!(wrote.old, 0, "mapping over a mapping");
            H::invalidate_page(addr);
            Ok(())
        }

        fn unmap_page(space: Space, addr: usize) -> Option<Entry> {
            let s = storage();
            let (root, owner) = where_is(s, space)?;
            let mut pool = H::Format::pool(&mut s.owners);
            let mut sink = Sink::<H>::new();
            let wrote = pool
                .write_page(root, owner, addr, 0, &mut sink)
                .expect("taking away needs no tables");
            H::entries_told();
            if wrote.freed_table {
                H::invalidate_walks(addr);
            } else {
                H::invalidate_page(addr);
            }
            (wrote.old != 0).then(|| Entry {
                phys: page_phys::<H>(wrote.old),
                track: page_track::<H>(wrote.old),
            })
        }

        fn read_page(space: Space, addr: usize) -> Option<Entry> {
            let s = storage();
            let (root, _) = where_is(s, space)?;
            let pool = H::Format::pool(&mut s.owners);
            let entry = pool.read_page(root, addr);
            H::entries_told();
            (entry != 0).then(|| Entry {
                phys: page_phys::<H>(entry),
                track: page_track::<H>(entry),
            })
        }

        fn change_page(space: Space, addr: usize, attr: Attr, track: impl Fn(Track) -> Track) -> Track {
            let s = storage();
            let (root, owner) = where_is(s, space).expect("changing what isn't mapped");
            let mut pool = H::Format::pool(&mut s.owners);
            let mut sink = Sink::<H>::new();
            let mut change = |old: u64| page_entry::<H>(page_phys::<H>(old), attr, track(page_track::<H>(old)));
            let before = pool.read_page(root, addr);
            assert_ne!(before, 0, "changing what isn't mapped");
            let old = if (before ^ change(before)) & H::BREAK_TO_CHANGE != 0 {
                // Another kind of memory, on hardware that wants the old entry gone first, from everywhere.
                let wrote = pool
                    .write_page(root, owner, addr, 0, &mut sink)
                    .expect("taking away needs no tables");
                H::invalidate_page_everywhere(addr);
                pool.write_page(root, owner, addr, change(wrote.old), &mut sink)
                    .expect("any table that was taken away just now is there to use");
                wrote.old
            } else {
                pool.change_page(root, addr, &mut change, &mut sink)
            };
            H::entries_told();
            H::invalidate_page(addr);
            page_track::<H>(old)
        }

        fn flush_page(addr: usize) {
            H::invalidate_page(addr);
        }
    }
}
