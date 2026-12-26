//! Virtual memory by pages, as Zephyr's `kernel/mm.h`: `k_mem_map`, `k_mem_unmap`, `k_mem_phys_map`.
//!
//! Everything else in this kernel is identity mapped, by maps built whole ahead of time (§7.8). What's
//! mapped here is away from all that, in a window of addresses that has its own page tables, changed
//! a page at a time as this goes along. Each mapping has a page either side of it that's never mapped, so
//! running off either end faults. Frames come from the top of the memory the heap would have had.
//!
//! The kernel's part of the window can be seen on every map. Each domain's part can be seen on that
//! domain's map alone, and its mappings are given to that domain like any other memory, with system
//! calls checking them as usual.
//!
//! With `CONFIG_DEMAND_PAGING`, what's mapped here doesn't have to be in memory: see [`paging`].

#[cfg(CONFIG_DEMAND_PAGING)]
pub mod paging;

use crate::lock::{KCell, KernelGuard};
use hermes_drivers::memprot::window::{PageMapper, Track};
use hermes_drivers::memprot::{GRANULE, Protection};
use hermes_kcore::pagetable::Attr;
use hermes_kcore::vmem::{Bitmap, Mapping, MappingError, Mappings, bitmap_words};

pub use hermes_kcore::vmem::{MapFlags, Space};

const KERNEL_PAGES: usize = hermes_config::MM_VIRT_PAGES as usize;
const USER_PAGES: usize = hermes_config::MM_USER_VIRT_PAGES as usize;
#[cfg(CONFIG_DEMAND_PAGING)]
pub(crate) const PAGES: usize = KERNEL_PAGES + USER_PAGES;
pub(crate) const FRAMES: usize = hermes_config::MM_FRAMES as usize;
const MAX_MAPPINGS: usize = hermes_config::MM_MAX_MAPPINGS as usize;
const GUARD_PAGES: usize = 1;

/// Why a mapping couldn't be made or changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MmError {
    /// `CONFIG_MM_VIRT_PAGES` or `CONFIG_MM_USER_VIRT_PAGES` is used up, or too fragmented.
    NoAddresses,
    /// No frames: `CONFIG_MM_FRAMES`.
    NoFrames,
    /// The page table pool is empty: `CONFIG_MMU_TABLE_POOL`.
    NoTables,
    /// `CONFIG_MM_MAX_MAPPINGS`.
    TooManyMappings,
    /// Flags that make no sense together.
    BadFlags,
    /// Not whole pages, or an empty range.
    Misaligned,
    /// That's not something that's mapped, as a whole.
    NotMapped,
    /// Pinned, or it would leave no frames for paging.
    Pinned,
    /// The store has no room: `CONFIG_DEMAND_PAGING`'s pages all have a place reserved in it.
    NoStore,
    /// The domain can't take that on: its regions are full.
    Domain,
}

impl From<MappingError> for MmError {
    fn from(error: MappingError) -> Self {
        match error {
            MappingError::NotMapped => Self::NotMapped,
            MappingError::TableFull => Self::TooManyMappings,
        }
    }
}

struct State {
    kernel_addresses: Bitmap<{ bitmap_words(KERNEL_PAGES) }>,
    user_addresses: Bitmap<{ bitmap_words(USER_PAGES) }>,
    mappings: Mappings<MAX_MAPPINGS>,
    #[cfg(not(CONFIG_DEMAND_PAGING))]
    frames: Bitmap<{ bitmap_words(FRAMES) }>,
}

static STATE: KCell<State> = KCell::new(State {
    kernel_addresses: Bitmap::new(),
    user_addresses: Bitmap::new(),
    mappings: Mappings::new(),
    #[cfg(not(CONFIG_DEMAND_PAGING))]
    frames: Bitmap::new(),
});

unsafe extern "C" {
    // Only the addresses matter, so the type is an opaque placeholder.
    static __heap_start: u8;
    static __heap_end: u8;
}

/// Where frames come from: the very top of what's left of RAM, on page boundaries.
pub(crate) fn frame_pool() -> (usize, usize) {
    let end = &raw const __heap_end as usize & !(GRANULE - 1);
    let start = end - FRAMES * GRANULE;
    assert!(
        start >= &raw const __heap_start as usize,
        "RAM has no room for CONFIG_MM_FRAMES"
    );
    (start, end)
}

pub(crate) fn frame_address(frame: usize) -> usize {
    frame_pool().0 + frame * GRANULE
}

pub(crate) fn init() {
    let (kernel, user) = <Protection as PageMapper>::window();
    assert!(
        kernel + KERNEL_PAGES * GRANULE <= user,
        "the two parts of the window overlap"
    );
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    state.kernel_addresses.init(KERNEL_PAGES);
    state.user_addresses.init(USER_PAGES);
    #[cfg(not(CONFIG_DEMAND_PAGING))]
    state.frames.init(FRAMES);
    #[cfg(CONFIG_DEMAND_PAGING)]
    paging::init(&mut guard);
}

/// The number of a page, across both parts of the window, and where it is.
pub(crate) fn page_of(addr: usize) -> Option<usize> {
    let (kernel, user) = <Protection as PageMapper>::window();
    if addr >= kernel && addr < kernel + KERNEL_PAGES * GRANULE {
        Some((addr - kernel) / GRANULE)
    } else if addr >= user && addr < user + USER_PAGES * GRANULE {
        Some(KERNEL_PAGES + (addr - user) / GRANULE)
    } else {
        None
    }
}

pub(crate) fn address_of(page: usize) -> usize {
    let (kernel, user) = <Protection as PageMapper>::window();
    if page < KERNEL_PAGES {
        kernel + page * GRANULE
    } else {
        user + (page - KERNEL_PAGES) * GRANULE
    }
}

fn pages_of(size: usize) -> Result<usize, MmError> {
    if size == 0 || !size.is_multiple_of(GRANULE) {
        return Err(MmError::Misaligned);
    }
    Ok(size / GRANULE)
}

/// Takes addresses for `pages`, with their guard pages, and returns the first page after the guard.
fn take_addresses(state: &mut State, space: Space, pages: usize) -> Result<usize, MmError> {
    let total = pages + 2 * GUARD_PAGES;
    let start = match space {
        Space::Kernel => state.kernel_addresses.alloc_run(total),
        Space::Domain(_) => state.user_addresses.alloc_run(total).map(|start| KERNEL_PAGES + start),
    };
    Ok(start.ok_or(MmError::NoAddresses)? + GUARD_PAGES)
}

fn give_addresses(state: &mut State, space: Space, first_page: usize, pages: usize) {
    let total = pages + 2 * GUARD_PAGES;
    let start = first_page - GUARD_PAGES;
    match space {
        Space::Kernel => state.kernel_addresses.release_run(start, total),
        Space::Domain(_) => state.user_addresses.release_run(start - KERNEL_PAGES, total),
    }
}

fn add_mapping(space: Space, pages: usize, anon: bool) -> Result<usize, MmError> {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    let first_page = take_addresses(state, space, pages)?;
    let mapping = Mapping {
        first_page,
        pages,
        space,
        anon,
    };
    if let Err(error) = state.mappings.add(mapping) {
        give_addresses(state, space, first_page, pages);
        return Err(error.into());
    }
    Ok(first_page)
}

fn remove_mapping(mapping: Mapping) {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    state.mappings.remove(mapping.first_page);
    give_addresses(state, mapping.space, mapping.first_page, mapping.pages);
}

/// Under the lock, after a window's entry was taken away, or made to allow less or to say less than
/// it did: has every other CPU forget what its TLB had of it, and waits until they have. Until then one
/// of them could still be reading and writing the frame through the entry it remembers, so nothing may
/// look at the frame, or give it to anything else, before this. On one CPU there's nobody to tell.
pub(crate) fn forget_elsewhere(_guard: &mut KernelGuard) {
    #[cfg(CONFIG_SMP)]
    crate::smp::shootdown::everyone_else();
}

/// As [`forget_elsewhere`], for entries changed in more than one hold of the lock, with this CPU told as
/// well: a thread can be moved to another between two of them, and each change was only forgotten by the CPU
/// that made it.
fn forget_everywhere(_guard: &mut KernelGuard) {
    #[cfg(CONFIG_SMP)]
    crate::smp::shootdown::everyone();
}

/// Whether the other CPUs have to be told of a page mapped where nothing was, once for each call that maps some. What
/// paging brings in needs nobody told, as a CPU that remembers there was nothing faults, and the fault finds the
/// entry right and has that CPU forget. A fault anywhere else in the window is the end, and so is one on a page that's
/// pinned, or mapped with [`MapFlags::LOCK`], if it's in an interrupt handler or with interrupts masked.
#[cfg(CONFIG_SMP)]
const TELL_OF_NEW: bool = <Protection as PageMapper>::REMEMBERS_ABSENT;
#[cfg(not(CONFIG_SMP))]
const TELL_OF_NEW: bool = false;

#[cfg(any(CONFIG_USERSPACE, not(CONFIG_DEMAND_PAGING)))]
fn from_mem(_: hermes_drivers::memprot::MemError) -> MmError {
    MmError::NoTables
}

/// Maps `size` bytes of memory, whole pages, and returns where.
///
/// It's zeros unless [`MapFlags::UNINIT`]. With demand paging it needn't be in memory until it's
/// used, unless [`MapFlags::LOCK`].
pub fn map_anon(size: usize, flags: MapFlags) -> Result<*mut u8, MmError> {
    map_anon_in(Space::Kernel, size, flags)
}

/// As [`map_anon`], for a domain's threads, as [`MapFlags::USER`] says that means. The kernel's own
/// threads can't reach it directly.
#[cfg(CONFIG_USERSPACE)]
pub fn map_anon_for(domain: crate::domain::DomainId, size: usize, flags: MapFlags) -> Result<*mut u8, MmError> {
    if !flags.contains(MapFlags::USER) {
        return Err(MmError::BadFlags);
    }
    let space = Space::Domain(domain.0);
    <Protection as PageMapper>::prepare_space(space).map_err(from_mem)?;
    let memory = map_anon_in(space, size, flags)?;
    let access = if flags.contains(MapFlags::RW) {
        crate::domain::Access::ReadWrite
    } else if flags.contains(MapFlags::X) {
        crate::domain::Access::ReadExecute
    } else {
        crate::domain::Access::ReadOnly
    };
    let region = crate::domain::Region::new(memory as usize, size, access);
    if crate::domain::add_region(domain, region).is_err() {
        // SAFETY: nobody's had it yet.
        let _ = unsafe { unmap(memory, size) };
        return Err(MmError::Domain);
    }
    Ok(memory)
}

fn map_anon_in(space: Space, size: usize, flags: MapFlags) -> Result<*mut u8, MmError> {
    let attr = flags.attr().map_err(|_| MmError::BadFlags)?;
    if flags.contains(MapFlags::DEVICE) {
        return Err(MmError::BadFlags);
    }
    if matches!(space, Space::Kernel) == flags.contains(MapFlags::USER) {
        return Err(MmError::BadFlags);
    }
    let pages = pages_of(size)?;
    let first_page = add_mapping(space, pages, true)?;
    let mapping = Mapping {
        first_page,
        pages,
        space,
        anon: true,
    };
    #[cfg(CONFIG_DEMAND_PAGING)]
    let result = paging::map(mapping, attr, flags);
    #[cfg(not(CONFIG_DEMAND_PAGING))]
    let result = map_frames(mapping, attr, flags);
    if let Err(error) = result {
        remove_mapping(mapping);
        return Err(error);
    }
    Ok(address_of(first_page) as *mut u8)
}

/// Everything in memory from the start, when nothing can go anywhere else.
#[cfg(not(CONFIG_DEMAND_PAGING))]
fn map_frames(mapping: Mapping, attr: Attr, flags: MapFlags) -> Result<(), MmError> {
    for offset in 0..mapping.pages {
        let result = (|| {
            let frame = {
                let mut guard = KernelGuard::lock();
                STATE.get(&mut guard.token).frames.alloc().ok_or(MmError::NoFrames)?
            };
            let phys = frame_address(frame);
            if !flags.contains(MapFlags::UNINIT) {
                // SAFETY: the frame is free, and only this has it, by its address in the identity map.
                unsafe { (phys as *mut u8).write_bytes(0, GRANULE) };
            }
            let _guard = KernelGuard::lock();
            <Protection as PageMapper>::map_page(
                mapping.space,
                address_of(mapping.first_page + offset),
                phys as u64,
                attr,
                Track::USED,
            )
            .map_err(from_mem)
            .inspect_err(|_| {
                let mut guard = KernelGuard::lock();
                STATE.get(&mut guard.token).frames.release(frame);
            })
        })();
        if let Err(error) = result {
            unmap_frames(mapping, offset);
            return Err(error);
        }
    }
    // Each page in a hold of its own, so this may not be the CPU that mapped, and forgot, the first of them.
    if TELL_OF_NEW {
        forget_everywhere(&mut KernelGuard::lock());
    }
    Ok(())
}

#[cfg(not(CONFIG_DEMAND_PAGING))]
fn unmap_frames(mapping: Mapping, count: usize) {
    for offset in 0..count {
        let mut guard = KernelGuard::lock();
        let addr = address_of(mapping.first_page + offset);
        if let Some(entry) = <Protection as PageMapper>::unmap_page(mapping.space, addr) {
            forget_elsewhere(&mut guard);
            let frame = (entry.phys as usize - frame_pool().0) / GRANULE;
            STATE.get(&mut guard.token).frames.release(frame);
        }
    }
}

/// Takes away a whole mapping, of any kind, from where it starts, by the size it was mapped with.
///
/// With a domain's, the domain loses it too, and its threads had better not be using it, as their
/// system calls could be under way with it pinned, in which case this says so.
///
/// # Safety
/// Nothing may use the memory afterwards.
pub unsafe fn unmap(memory: *mut u8, size: usize) -> Result<(), MmError> {
    let pages = pages_of(size)?;
    let first_page = page_of(memory as usize).ok_or(MmError::NotMapped)?;
    if !(memory as usize).is_multiple_of(GRANULE) {
        return Err(MmError::Misaligned);
    }
    let mapping = {
        let mut guard = KernelGuard::lock();
        STATE.get(&mut guard.token).mappings.exact(first_page, pages)?
    };
    #[cfg(CONFIG_DEMAND_PAGING)]
    if mapping.anon {
        paging::unmap(mapping)?;
    }
    #[cfg(not(CONFIG_DEMAND_PAGING))]
    if mapping.anon {
        unmap_frames(mapping, pages);
    }
    if !mapping.anon {
        let mut guard = KernelGuard::lock();
        for page in first_page..first_page + pages {
            <Protection as PageMapper>::unmap_page(mapping.space, address_of(page));
        }
        forget_elsewhere(&mut guard);
    }
    #[cfg(CONFIG_USERSPACE)]
    if let Space::Domain(domain) = mapping.space {
        crate::domain::remove_window_region(domain, memory as usize, size);
    }
    remove_mapping(mapping);
    Ok(())
}

/// Maps some physical memory, or devices with [`MapFlags::DEVICE`], at an address of its own. For the
/// kernel only: anything for user mode comes from [`map_anon_for`]. As `k_mem_phys_map`.
pub fn map_phys(phys: usize, size: usize, flags: MapFlags) -> Result<*mut u8, MmError> {
    if !phys.is_multiple_of(GRANULE) {
        return Err(MmError::Misaligned);
    }
    let pages = pages_of(size)?;
    let attr = flags.attr().map_err(|_| MmError::BadFlags)?;
    if flags.contains(MapFlags::USER) {
        return Err(MmError::BadFlags);
    }
    let first_page = add_mapping(Space::Kernel, pages, false)?;
    let mapping = Mapping {
        first_page,
        pages,
        space: Space::Kernel,
        anon: false,
    };
    let mut guard = KernelGuard::lock();
    for offset in 0..pages {
        let at = address_of(first_page + offset);
        let result = <Protection as PageMapper>::map_page(
            Space::Kernel,
            at,
            (phys + offset * GRANULE) as u64,
            attr,
            Track::USED,
        );
        if result.is_err() {
            for undo in 0..offset {
                <Protection as PageMapper>::unmap_page(Space::Kernel, address_of(first_page + undo));
            }
            // Nobody has been given the address, but a CPU can have looked ahead through it, and the addresses
            // and the tables are about to be anyone's.
            if offset > 0 {
                forget_elsewhere(&mut guard);
            }
            remove_mapping(mapping);
            return Err(MmError::NoTables);
        }
    }
    if TELL_OF_NEW {
        forget_elsewhere(&mut guard);
    }
    Ok(address_of(first_page) as *mut u8)
}

/// Changes what a mapping's pages allow, for any stretch of them.
///
/// # Safety
/// Whatever's using the memory has to expect that. Making it executable makes it code.
pub unsafe fn protect(memory: *mut u8, size: usize, flags: MapFlags) -> Result<(), MmError> {
    let attr = flags.attr().map_err(|_| MmError::BadFlags)?;
    let pages = pages_of(size)?;
    if !(memory as usize).is_multiple_of(GRANULE) {
        return Err(MmError::Misaligned);
    }
    let first_page = page_of(memory as usize).ok_or(MmError::NotMapped)?;
    let mapping = {
        let mut guard = KernelGuard::lock();
        STATE.get(&mut guard.token).mappings.covering(first_page, pages)?
    };
    if flags.contains(MapFlags::USER) != matches!(mapping.space, Space::Domain(_)) {
        return Err(MmError::BadFlags);
    }
    // What system calls will allow has to agree, and the domain has one region for a mapping.
    #[cfg(CONFIG_USERSPACE)]
    if let Space::Domain(domain) = mapping.space {
        if first_page != mapping.first_page || pages != mapping.pages {
            return Err(MmError::BadFlags);
        }
        let access = if flags.contains(MapFlags::RW) {
            crate::domain::Access::ReadWrite
        } else if flags.contains(MapFlags::X) {
            crate::domain::Access::ReadExecute
        } else {
            crate::domain::Access::ReadOnly
        };
        crate::domain::change_window_region(domain, memory as usize, size, access);
    }
    // Each entry changes in place, so a CPU using the pages meanwhile goes on finding them, as they
    // were or as they're to be. TLBs have them as they were until told, and every CPU is told once, for
    // all of the pages, before this returns: what they allow less of is refused from then on, and may be
    // refused or not before. The lock is let go between pages, as there can be many.
    let mut changed = false;
    for page in first_page..first_page + pages {
        changed |= protect_page(&mut KernelGuard::lock(), mapping, page, attr);
    }
    if changed {
        forget_everywhere(&mut KernelGuard::lock());
    }
    if flags.contains(MapFlags::X) {
        for page in first_page..first_page + pages {
            sync_code(mapping.space, page);
        }
    }
    Ok(())
}

/// Changes what one page allows, and says if that changed an entry, which is then still as it was in other
/// CPUs' TLBs.
fn protect_page(guard: &mut KernelGuard, mapping: Mapping, page: usize, attr: Attr) -> bool {
    #[cfg(CONFIG_DEMAND_PAGING)]
    if mapping.anon {
        match paging::protect_page(guard, mapping.space, page, attr) {
            paging::Protected::NotPaged => {}
            paging::Protected::NotResident => return false,
            paging::Protected::Entry => return true,
        }
    }
    #[cfg(not(CONFIG_DEMAND_PAGING))]
    let _ = guard;
    <Protection as PageMapper>::change_page(mapping.space, address_of(page), attr, |_| Track::USED);
    true
}

/// Code in a page has just changed, and it may not all be in memory, which is then seen to when it arrives.
fn sync_code(space: Space, page: usize) {
    use crate::{Arch, Cpu};
    let _guard = KernelGuard::lock();
    if let Some(entry) = <Protection as PageMapper>::read_page(space, address_of(page)) {
        Cpu::sync_icache(entry.phys as usize, GRANULE);
    }
}

/// Frames that aren't in use, for tests and the curious.
pub fn free_frames() -> usize {
    #[cfg(CONFIG_DEMAND_PAGING)]
    {
        paging::free_frames()
    }
    #[cfg(not(CONFIG_DEMAND_PAGING))]
    {
        let mut guard = KernelGuard::lock();
        STATE.get(&mut guard.token).frames.free_count()
    }
}

/// Whether a domain has anything mapped, which its tables can't be freed with.
#[cfg(CONFIG_USERSPACE)]
pub(crate) fn domain_has_mappings(token: &mut crate::lock::Token, domain: u16) -> bool {
    STATE.get(token).mappings.any_in(Space::Domain(domain))
}

/// Whether an address is one of a window's. What's there needs care that the identity-mapped doesn't.
#[cfg(CONFIG_USERSPACE)]
pub(crate) fn in_window(addr: usize) -> bool {
    page_of(addr).is_some()
}

/// A stack for a kernel thread, with a guard page either side. Running off the end of it is a fatal
/// exception at the first access, rather than whatever comes after a stack in memory, but only if
/// there's no way past the guard page: code with bigger frames than a page could still skip it.
pub fn map_stack(size: usize) -> Result<(*mut u8, usize), MmError> {
    Ok((map_anon(size, MapFlags::RW.union(MapFlags::LOCK))?, size))
}
