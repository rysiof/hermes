//! What the two MMU drivers share: the kernel's map, and one map per domain made from it.

use super::{Access, MemError, Region};
use core::cell::UnsafeCell;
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

// Owners of tables. Domains take the numbers after these.
const OWNER_KERNEL: u16 = 1;
const OWNER_SPARE: u16 = 2;
const FIRST_DOMAIN_OWNER: u16 = 3;

/// Where a kind of page table lives. Tables of the usual shape, those of a [`Format`], are in a pool
/// here; a format of another shape brings its own.
pub trait TableKind {
    type Pool<'a>: PageTables
    where
        Self: 'a;
    fn pool(owners: &mut [u16]) -> Self::Pool<'_>;
    /// The address to hand the hardware for a root, as made by `pool`.
    fn root_phys(root: usize) -> u64;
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
        tables().as_ptr() as u64 + (root * PAGE_SIZE) as u64
    }
}

/// A CPU's way of using page tables.
pub trait MmuHardware {
    type Format: TableKind;
    /// The kernel's memory-mapped devices, as a range of whole pages.
    const DEVICES: &'static [(usize, usize)];
    /// All the RAM there is. Everything in it that's not otherwise spoken for is kernel data.
    const RAM: (usize, usize);
    /// Starts using the table at `root`, discarding whatever was cached from the last one.
    fn set_root(root: u64);
}

struct Pools(UnsafeCell<PoolStorage>);

// SAFETY: the kernel only calls the driver with interrupts masked, on the single CPU.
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
    active: Option<usize>,
}

static POOLS: Pools = Pools(UnsafeCell::new(PoolStorage {
    owners: [0; POOL_TABLES],
    kernel_root: 0,
    domain_roots: [None; MAX_DOMAINS],
    domain_regions: [[None; MAX_REGIONS]; MAX_DOMAINS],
    kernel_code: [None; MAX_KERNEL_CODE],
    active: None,
}));

fn tables() -> &'static mut [Table] {
    // SAFETY: as for `storage`. The MMU reads these too, but never through a reference.
    unsafe { &mut *TABLES.0.get() }
}

fn storage() -> &'static mut PoolStorage {
    // SAFETY: as on the Sync impl. Each driver entry point takes this once, and the MMU
    // only ever reads the tables, so there's no other access while it's in use.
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
    for (start, size, attr) in image_layout() {
        map(start, size, attr)?;
    }
    for (start, size) in code.iter().flatten() {
        map(*start, *size, Attr::KernelCode)?;
    }
    Ok(root)
}

fn build_domain(
    pool: &mut impl PageTables,
    kernel_root: usize,
    owner: u16,
    regions: impl Iterator<Item = Region>,
) -> Result<usize, MemError> {
    let root = pool.clone_root(kernel_root, owner).map_err(|_| MemError::OutOfTables)?;
    for region in regions {
        pool.map(root, owner, region.start, region.size, user_attr(region.access))
            .map_err(|_| MemError::OutOfTables)?;
    }
    Ok(root)
}

/// Builds the kernel's map and starts using it.
pub fn init<H: MmuHardware>() {
    let s = storage();
    let mut pool = H::Format::pool(&mut s.owners);
    let root =
        build_kernel::<H>(&mut pool, OWNER_KERNEL, &[]).expect("CONFIG_MMU_TABLE_POOL is too small for the kernel");
    s.kernel_root = root;
    H::set_root(H::Format::root_phys(root));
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
    let root = match build_domain(&mut pool, kernel_root, OWNER_SPARE, regions.iter().copied()) {
        Ok(root) => root,
        Err(error) => {
            pool.free_owner(OWNER_SPARE);
            return Err(error);
        }
    };
    // The hardware mustn't be left on tables about to be reused.
    if s.active == Some(domain) {
        H::set_root(H::Format::root_phys(kernel_root));
        s.active = None;
    }
    pool.free_owner(domain_owner(domain));
    pool.rename_owner(OWNER_SPARE, domain_owner(domain));
    s.domain_roots[domain] = Some(root);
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
    if s.active == Some(domain) {
        H::set_root(H::Format::root_phys(kernel_root));
        s.active = None;
    }
    pool.free_owner(domain_owner(domain));
    s.domain_roots[domain] = None;
    s.domain_regions[domain] = [None; MAX_REGIONS];
}

pub fn activate<H: MmuHardware>(domain: u16) {
    let domain = domain as usize;
    let s = storage();
    if let Some(root) = s.domain_roots[domain] {
        H::set_root(H::Format::root_phys(root));
        s.active = Some(domain);
    }
}

pub fn deactivate<H: MmuHardware>() {
    let s = storage();
    H::set_root(H::Format::root_phys(s.kernel_root));
    s.active = None;
}

/// Changes what the kernel may run. This needs a new kernel map, and domains share parts of
/// the old one, so all of them are rebuilt on it, with none of those tables in use meanwhile.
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
    let new_root = match build_kernel::<H>(&mut pool, OWNER_SPARE, &code) {
        Ok(root) => root,
        Err(error) => {
            pool.free_owner(OWNER_SPARE);
            s.kernel_code = before;
            return Err(error);
        }
    };
    // Off every old table, then the old tables go, then the new owners get their names.
    H::set_root(H::Format::root_phys(new_root));
    pool.free_owner(OWNER_KERNEL);
    for domain in 0..MAX_DOMAINS {
        pool.free_owner(domain_owner(domain));
    }
    pool.rename_owner(OWNER_SPARE, OWNER_KERNEL);
    s.kernel_root = new_root;
    for domain in 0..MAX_DOMAINS {
        if s.domain_roots[domain].is_some() {
            let regions = s.domain_regions[domain];
            let root = build_domain(
                &mut pool,
                new_root,
                domain_owner(domain),
                regions.iter().flatten().copied(),
            )
            // It fitted before, and the kernel's new map differs by at most one split.
            .expect("CONFIG_MMU_TABLE_POOL is too small to rebuild the domains");
            s.domain_roots[domain] = Some(root);
        }
    }
    if let Some(root) = s.active.and_then(|d| s.domain_roots[d]) {
        H::set_root(H::Format::root_phys(root));
    }
    Ok(())
}
