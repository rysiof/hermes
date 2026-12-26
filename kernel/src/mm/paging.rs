//! Demand paging, as Zephyr's `CONFIG_DEMAND_PAGING`: a page fault brings a page in, evicting another
//! to a backing store when frames run out, and the access goes on as if nothing had happened. The
//! decisions are `kcore::paging`'s, and this carries them out.
//!
//! **Who may fault.** Threads, in the kernel or in user mode. A fault in an interrupt handler or with
//! interrupts masked can't wait for a disk, and would hang if it tried, so it panics. So does one in a
//! store's own code, on a page it's paging for. Page tables aren't in any of this: they're in their
//! static pool, and nothing here could evict one.
//!
//! **A frame's two addresses.** Every frame is also in the kernel's identity map, which is how it's
//! read and written while it has no other mapping. That makes it the kernel's job to be sure no other
//! mapping is in use by then: the entry goes, with the TLB's copy, before anything looks at the frame.
//!
//! **While a thread has a page on the way** it can't be killed, as nothing else can finish the job.
//! [`crate::thread::kill`] waits until it's done.

use super::{
    MmError, PAGES, Space, TELL_OF_NEW, address_of, forget_elsewhere, forget_everywhere, frame_address, page_of,
};
use crate::lock::{KCell, KernelGuard};
use crate::sync::Mutex;
use crate::thread::{self, WaitList};
use crate::time::Timeout;
use crate::{Arch, Cpu};
use alloc::boxed::Box;
use hermes_drivers::memprot::window::{PageMapper, Track};
use hermes_drivers::memprot::{GRANULE, Protection};
use hermes_kcore::pagetable::Attr;
use hermes_kcore::paging::spurious::Spurious;
use hermes_kcore::paging::{
    Evicted, Kind, Page, PageError, PageHardware, Pager, Requester, Source, State, Step, Victim,
};
use hermes_kcore::vmem::{MapFlags, Mapping, bitmap_words};

pub use hermes_kcore::paging::Stats;
pub use hermes_kcore::paging::store::{DiskStore, PageStore, RamStore, StoreError};

extern crate alloc;

const FRAMES: usize = super::FRAMES;
#[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
const THREADS: usize = hermes_config::MAX_THREADS as usize;

#[cfg(CONFIG_DEMAND_PAGING_EVICTION_LRU)]
type Policy = hermes_kcore::paging::eviction::Lru<FRAMES>;
#[cfg(CONFIG_DEMAND_PAGING_EVICTION_LRU)]
const fn new_policy() -> Policy {
    Policy::new()
}
#[cfg(CONFIG_DEMAND_PAGING_EVICTION_NRU)]
type Policy = hermes_kcore::paging::eviction::Nru;
#[cfg(CONFIG_DEMAND_PAGING_EVICTION_NRU)]
const fn new_policy() -> Policy {
    Policy::new(hermes_config::DEMAND_PAGING_NRU_PERIOD)
}

type ThePager = Pager<PAGES, FRAMES, { bitmap_words(FRAMES) }, { bitmap_words(PAGES) }, Policy>;

struct PagingState {
    pager: ThePager,
    /// Faults that needed no change, as one that happens twice on a CPU that's forgotten the page
    /// can't be fixed by anything here: the hardware won't have the entry for some reason of its own.
    /// Every change to an entry of paging's is told to this, in the hold of the lock it's made in.
    spurious: Spurious<{ thread::CPUS }>,
    #[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
    thread_stats: [Stats; THREADS],
}

static STATE: KCell<PagingState> = KCell::new(PagingState {
    pager: Pager::new(new_policy()),
    spurious: Spurious::new(),
    #[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
    thread_stats: [Stats::new(); THREADS],
});

/// Everyone waiting for a page to get anywhere. They all go and look when one has.
static WAITERS: KCell<WaitList> = KCell::new(WaitList::new());

/// The store has one thread in at a time. A mutex, as its holder blocks, and a thread may be waiting
/// for a page that matters more than the one that's being read for someone else.
static STORE_LOCK: Mutex = Mutex::new();

struct StorePointer(Option<*mut dyn PageStore>);

// SAFETY: the pointer is only used by whoever holds `STORE_LOCK`.
unsafe impl Send for StorePointer {}

static STORE: KCell<StorePointer> = KCell::new(StorePointer(None));

pub(crate) fn init(guard: &mut KernelGuard) {
    STATE.get(&mut guard.token).pager.init(FRAMES, 0);
}

/// Says where pages go. Once only, before anything's mapped that needs it; it stays for good.
pub fn set_store(store: impl PageStore + 'static) {
    let slots = store.slots().min(PAGES);
    let store: *mut dyn PageStore = Box::into_raw(Box::new(store));
    let mut guard = KernelGuard::lock();
    let held = STORE.get(&mut guard.token);
    assert!(held.0.is_none(), "there's only one store");
    held.0 = Some(store);
    STATE.get(&mut guard.token).pager.set_slots(slots);
}

fn space_of(page: &Page) -> Space {
    match page.owner {
        0 => Space::Kernel,
        owner => Space::Domain(owner - 1),
    }
}

fn owner_of(space: Space) -> u16 {
    match space {
        Space::Kernel => 0,
        Space::Domain(domain) => domain + 1,
    }
}

/// The page tables, for the policy that chooses who goes.
struct Hardware {
    /// Some page's entry was changed to say less than it did.
    cleared: bool,
}

impl PageHardware for Hardware {
    fn track(&mut self, index: usize, page: &Page) -> Track {
        <Protection as PageMapper>::read_page(space_of(page), address_of(index))
            .expect("a resident page has an entry")
            .track
    }

    fn clear_accessed(&mut self, index: usize, page: &Page) {
        <Protection as PageMapper>::change_page(space_of(page), address_of(index), page.attr, |was| Track {
            accessed: false,
            ..was
        });
        self.cleared = true;
    }
}

/// Who goes next, by the policy, which may clear pages' accessed bits as it looks. A CPU that still
/// had one of those in its TLB would go on using the page without the entry ever saying so again, and
/// the policy would take the busiest page for the idlest. Nobody's told here, as a policy only clears
/// bits of candidates, on its way to choosing one of them: so whenever any were cleared someone was
/// chosen, and [`resident`] evicts them in the same hold of the lock, where [`evict`] tells every CPU
/// to forget everything. By the time anything's chosen again, each has had to walk the tables for
/// whatever it's used since. When there's a wait instead, there were no candidates, and nothing was
/// cleared.
fn choose_victim(guard: &mut KernelGuard) -> Victim {
    let mut hardware = Hardware { cleared: false };
    let state = STATE.get(&mut guard.token);
    let victim = state.pager.choose_victim(&mut hardware);
    if hardware.cleared {
        state.spurious.entry_changed();
    }
    victim
}

/// Runs something on the store, with the lock let go, as it can take a while.
fn with_store<R>(body: impl FnOnce(&mut dyn PageStore) -> R) -> R {
    STORE_LOCK.lock(Timeout::Forever).expect("waiting forever can't fail");
    let store = {
        let mut guard = KernelGuard::lock();
        STORE.get(&mut guard.token).0.expect("paging needs a store")
    };
    // SAFETY: from the box in `set_store`, which is never freed, and the mutex gives this thread
    // sole use of it.
    let result = body(unsafe { &mut *store });
    STORE_LOCK.unlock().expect("this thread holds it");
    result
}

/// Takes a victim out of the page tables, and writes it out if that's needed, with the lock let go
/// for that. This is where the order matters: see `kcore::paging`.
fn evict(mut guard: KernelGuard, index: usize) -> KernelGuard {
    let space = space_of(STATE.get(&mut guard.token).pager.page(index));
    let entry = <Protection as PageMapper>::unmap_page(space, address_of(index)).expect("a resident page has an entry");
    // Another CPU can still have it in its TLB, and be writing to the frame. Not after this.
    forget_elsewhere(&mut guard);
    STATE.get(&mut guard.token).spurious.entry_changed();
    match STATE.get(&mut guard.token).pager.evict(index, entry.track) {
        Evicted::Done => {
            #[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
            {
                this_thread(&mut guard).clean_evictions += 1;
            }
            count_finished(&mut guard);
            guard
        }
        Evicted::Write { frame, slot } => {
            thread::paging_started(&mut guard);
            drop(guard);
            // SAFETY: the frame's mapping has just gone, so this thread has all there is of it.
            let bytes = unsafe { core::slice::from_raw_parts(frame_address(frame) as *const u8, GRANULE) };
            with_store(|store| store.write(slot, bytes))
                .unwrap_or_else(|error| panic!("paging: can't write page out: {error:?}"));
            let mut guard = KernelGuard::lock();
            STATE.get(&mut guard.token).pager.written(index);
            #[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
            {
                this_thread(&mut guard).dirty_evictions += 1;
            }
            thread::paging_finished(&mut guard);
            count_finished(&mut guard);
            guard
        }
    }
}

#[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
fn this_thread(guard: &mut KernelGuard) -> &mut Stats {
    let current = thread::kernel(guard).current().index();
    &mut STATE.get(&mut guard.token).thread_stats[current]
}

/// Whatever was waiting for something to finish gets to look again.
fn count_finished(guard: &mut KernelGuard) {
    wake_waiters(guard);
    thread::reschedule_unless_isr();
}

fn wait(guard: KernelGuard) -> KernelGuard {
    let _ = thread::wait(guard, &WAITERS, Timeout::Forever);
    KernelGuard::lock()
}

/// Fills a page's frame and maps it. All of this is under no lock, while the page says it's busy.
fn fill(mut guard: KernelGuard, index: usize, frame: usize, source: Source, dirty: bool) -> KernelGuard {
    thread::paging_started(&mut guard);
    drop(guard);
    let address = frame_address(frame);
    match source {
        // SAFETY: the frame has been set aside for this page, which has no mapping yet, and this
        // thread is what's filling it.
        Source::Zero => unsafe { (address as *mut u8).write_bytes(0, GRANULE) },
        Source::Nothing => {}
        Source::Store(slot) => {
            // SAFETY: as above.
            let bytes = unsafe { core::slice::from_raw_parts_mut(address as *mut u8, GRANULE) };
            with_store(|store| store.read(slot, bytes))
                .unwrap_or_else(|error| panic!("paging: can't read page in: {error:?}"));
        }
    }
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    state.pager.filled(index);
    let page = *state.pager.page(index);
    let track = Track {
        accessed: true,
        dirty: dirty && writable(page.attr),
    };
    <Protection as PageMapper>::map_page(space_of(&page), address_of(index), address as u64, page.attr, track)
        .expect("CONFIG_MMU_TABLE_POOL is too small for what's mapped");
    STATE.get(&mut guard.token).spurious.entry_changed();
    if matches!(page.attr, Attr::KernelCode | Attr::UserCode) {
        Cpu::sync_icache(address, GRANULE);
    }
    #[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
    match source {
        Source::Store(_) => this_thread(&mut guard).page_ins += 1,
        Source::Zero => this_thread(&mut guard).zero_fills += 1,
        Source::Nothing => {}
    }
    thread::paging_finished(&mut guard);
    count_finished(&mut guard);
    guard
}

fn writable(attr: Attr) -> bool {
    matches!(attr, Attr::KernelData | Attr::UserData | Attr::KernelDevice)
}

/// Whether a fault was on something, resident and all, that the entry says nothing's in the way of.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Touched {
    /// The entry changed.
    Changed,
    /// It says it's fine already, and this CPU's TLB has forgotten the page, in case it was behind.
    AlreadyFine,
    /// It says it's fine already, and no TLB can be why the access faulted: see [`Spurious`].
    Stuck,
}

/// A fault as the hardware reported it: the CPU it was taken on, which the thread may have left since,
/// the thread, and the address.
#[derive(Clone, Copy)]
struct Fault {
    cpu: usize,
    thread: usize,
    address: usize,
}

fn touch(guard: &mut KernelGuard, index: usize, want_dirty: bool, fault: Option<Fault>) -> Touched {
    let state = STATE.get(&mut guard.token);
    let page = *state.pager.page(index);
    let space = space_of(&page);
    let address = address_of(index);
    let entry = <Protection as PageMapper>::read_page(space, address).expect("a resident page has an entry");
    let wanted = |was: Track| Track {
        accessed: true,
        dirty: was.dirty || (want_dirty && writable(page.attr)),
    };
    if wanted(entry.track) == entry.track {
        // A TLB is behind the entry: another CPU changed it, or brought the page in while this thread
        // was on its way here. That's the TLB of the CPU the fault was taken on, which needn't be this
        // one any more. This one forgets the page, as it's where the access is tried next, and the
        // two are noted in the same hold of the lock as this, with interrupts masked, so "this CPU"
        // is one CPU throughout.
        <Protection as PageMapper>::flush_page(address);
        return match fault {
            Some(fault)
                if !state
                    .spurious
                    .already_fine(fault.cpu, Cpu::cpu_id(), fault.thread, fault.address) =>
            {
                Touched::Stuck
            }
            _ => Touched::AlreadyFine,
        };
    }
    // It allows more than it did, or says more, so a CPU that remembers the old one only faults, and
    // comes here to find that out: nobody has to be told. But any of them may now be behind.
    <Protection as PageMapper>::change_page(space, address, page.attr, wanted);
    state.spurious.entry_changed();
    Touched::Changed
}

/// Gets a page into memory, however long that takes, and hands back the lock with it still there. Or
/// `None`, if this isn't allowed or can't be done, having changed nothing. Needs interrupts on.
fn resident(index: usize, kind: Kind, who: Requester, fault: Option<Fault>) -> Option<(KernelGuard, Option<Touched>)> {
    let mut guard = KernelGuard::lock();
    let mut had_to_wait = false;
    loop {
        let state = STATE.get(&mut guard.token);
        match state.pager.fault(index, kind, who) {
            Step::Refuse => return None,
            Step::Touch => {
                let touched = touch(&mut guard, index, kind == Kind::Write, fault);
                return Some((guard, Some(touched)));
            }
            Step::Wait => {
                state.pager.stats.busy_waits += u64::from(!had_to_wait);
                #[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
                {
                    this_thread(&mut guard).busy_waits += u64::from(!had_to_wait);
                }
                had_to_wait = true;
                guard = wait(guard);
            }
            Step::Fill { frame, source } => {
                let guard = fill(guard, index, frame, source, kind == Kind::Write);
                return Some((guard, None));
            }
            Step::NeedFrame => match choose_victim(&mut guard) {
                Victim::Page(victim) => guard = evict(guard, victim),
                Victim::Wait => guard = wait(guard),
                Victim::None => panic!("paging: all frames are pinned, so nothing can come in"),
            },
        }
    }
}

/// Where a port's trap path sends a fault, with interrupts masked. True if the access can be tried again,
/// with them masked still. False if it's not paging's to deal with: for all it knows, a bad pointer.
#[unsafe(no_mangle)]
extern "C" fn hermes_page_fault(address: usize, flags: usize) -> bool {
    use hermes_arch_api::{FAULT_EXECUTE, FAULT_INTERRUPTS_ON, FAULT_USER, FAULT_WRITE};
    let Some(index) = page_of(address) else {
        return false;
    };
    let kind = if flags & FAULT_WRITE != 0 {
        Kind::Write
    } else if flags & FAULT_EXECUTE != 0 {
        Kind::Execute
    } else {
        Kind::Read
    };
    let from_user = flags & FAULT_USER != 0;
    let mut guard = KernelGuard::lock();
    let (current, domain) = {
        if !thread::scheduler_running(&mut guard) {
            panic!("paging: a page fault at {address:#x} before there are threads");
        }
        (thread::kernel(&mut guard).current().index(), {
            #[cfg(CONFIG_USERSPACE)]
            {
                thread::current_domain(&mut guard).map(|d| d.0)
            }
            #[cfg(not(CONFIG_USERSPACE))]
            {
                None::<u16>
            }
        })
    };
    let who = match (from_user, domain) {
        (true, Some(domain)) => Requester::User(domain),
        (true, None) => return false,
        (false, domain) => Requester::Kernel(domain),
    };
    if STATE.get(&mut guard.token).pager.refuses(index, kind, who) {
        return false;
    }
    assert!(
        !crate::irq::in_isr() && (from_user || flags & FAULT_INTERRUPTS_ON != 0),
        "paging: a page fault at {address:#x} in an interrupt handler or with interrupts masked"
    );
    assert!(
        !thread::in_paging(&mut guard),
        "paging: a page fault at {address:#x} by what's paging, as a store mustn't use paged memory"
    );
    // Whatever this thread was doing in the kernel, it's in a state where it can wait. It may be on
    // another CPU when it next has the lock, so where the fault was taken is noted first.
    let fault = Fault {
        cpu: Cpu::cpu_id(),
        thread: current,
        address,
    };
    drop(guard);
    Cpu::irq_enable();
    let handled = resident(index, kind, who, Some(fault)).map(|(mut guard, touched)| {
        let state = STATE.get(&mut guard.token);
        state.pager.stats.faults += 1;
        match touched {
            // A stale TLB entry is worth one try. If it's not that, it would go on for ever.
            Some(Touched::Stuck) => return false,
            Some(Touched::Changed) => {
                state.pager.stats.soft_faults += 1;
                #[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
                {
                    state.thread_stats[current].soft_faults += 1;
                }
            }
            Some(Touched::AlreadyFine) | None => {}
        }
        #[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
        {
            STATE.get(&mut guard.token).thread_stats[current].faults += 1;
        }
        true
    });
    let _ = Cpu::irq_lock();
    handled.unwrap_or(false)
}

fn from_page_error(error: PageError) -> MmError {
    match error {
        PageError::Pinned => MmError::Pinned,
        PageError::NotMapped => MmError::NotMapped,
        PageError::NoStore => MmError::NoStore,
    }
}

/// Makes a mapping's pages exist. If [`MapFlags::LOCK`], in memory and pinned, and for good, which
/// is also what lets that work with no store at all.
pub(super) fn map(mapping: Mapping, attr: Attr, flags: MapFlags) -> Result<(), MmError> {
    let owner = owner_of(mapping.space);
    let lock = flags.contains(MapFlags::LOCK);
    let uninit = flags.contains(MapFlags::UNINIT);
    {
        let mut guard = KernelGuard::lock();
        STATE
            .get(&mut guard.token)
            .pager
            .map(mapping.first_page, mapping.pages, attr, owner, uninit, !lock)
            .map_err(from_page_error)?;
    }
    if lock {
        if let Err(error) = pin_pages(mapping.first_page..mapping.first_page + mapping.pages) {
            // Which tells everyone of each page it takes back.
            let _ = unmap(mapping);
            return Err(error);
        }
        if TELL_OF_NEW {
            forget_everywhere(&mut KernelGuard::lock());
        }
    }
    Ok(())
}

fn unmap_page(index: usize) -> Result<(), MmError> {
    let mut guard = KernelGuard::lock();
    loop {
        let state = STATE.get(&mut guard.token);
        match state.pager.check_unmap(index).map_err(from_page_error)? {
            None => guard = wait(guard),
            Some(resident) => {
                if resident {
                    let space = space_of(state.pager.page(index));
                    <Protection as PageMapper>::unmap_page(space, address_of(index));
                    // Before its frame is anyone else's.
                    forget_elsewhere(&mut guard);
                }
                let state = STATE.get(&mut guard.token);
                state.spurious.entry_changed();
                state.pager.unmap(index);
                if resident {
                    // Someone may be waiting for a frame: see `Pager::choose_victim`.
                    count_finished(&mut guard);
                }
                return Ok(());
            }
        }
    }
}

/// Takes a whole mapping's pages away. Pinned ones stop that, before any of it has happened.
pub(super) fn unmap(mapping: Mapping) -> Result<(), MmError> {
    let range = mapping.first_page..mapping.first_page + mapping.pages;
    {
        let mut guard = KernelGuard::lock();
        let pager = &STATE.get(&mut guard.token).pager;
        if range
            .clone()
            .any(|page| pager.page(page).pins() > 0 && !pager.locked_for_good(page))
        {
            return Err(MmError::Pinned);
        }
    }
    {
        let mut guard = KernelGuard::lock();
        for page in range.clone() {
            let pager = &mut STATE.get(&mut guard.token).pager;
            if pager.locked_for_good(page) && pager.page(page).pins() > 0 {
                pager.unpin(page);
            }
        }
    }
    for page in range {
        unmap_page(page)?;
    }
    Ok(())
}

/// What [`protect_page`] found a page to be.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Protected {
    /// Not one of paging's after all.
    NotPaged,
    /// Changed, with no entry to change.
    NotResident,
    /// Its entry changed, and other CPUs' TLBs have the old one until they're told, which is the caller's
    /// to do, once for all the pages it changes.
    Entry,
}

/// Changes a page's attributes.
pub(super) fn protect_page(guard: &mut KernelGuard, space: Space, index: usize, attr: Attr) -> Protected {
    let state = STATE.get(&mut guard.token);
    let page = *state.pager.page(index);
    if page.state == State::Unmapped {
        return Protected::NotPaged;
    }
    if page.state == State::Resident {
        // What was written is noted below, from the entry's last moment: whatever the new entry can
        // say, it's for what happens next. A CPU that isn't told yet can still write through what its
        // TLB has, but only to a page that had been written already, which is what's noted, and stays
        // noted until the page is written out: one that hadn't has to walk the tables to say so in the
        // entry, and finds this one. And if the page goes before the caller has told them, `evict` does,
        // before it looks at the frame.
        //
        // A pinned page doesn't fault for anything it allows, and a first write is noted by a fault on
        // some hardware, so it's as good as written if it's now writable: as `pin_page` has it.
        let pinned = page.pins() > 0;
        let was = <Protection as PageMapper>::change_page(space, address_of(index), attr, |was| Track {
            accessed: was.accessed,
            dirty: writable(attr) && (was.dirty || pinned),
        });
        state.pager.set_attr(index, attr, Some(was));
        state.spurious.entry_changed();
        Protected::Entry
    } else {
        state.pager.set_attr(index, attr, None);
        Protected::NotResident
    }
}

pub(super) fn free_frames() -> usize {
    let mut guard = KernelGuard::lock();
    STATE.get(&mut guard.token).pager.free_frames()
}

/// Counts of everything so far.
pub fn stats() -> Stats {
    let mut guard = KernelGuard::lock();
    STATE.get(&mut guard.token).pager.stats
}

/// Counts of what a thread's faults have done, by thread number.
#[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
pub fn thread_stats(thread: usize) -> Stats {
    let mut guard = KernelGuard::lock();
    STATE.get(&mut guard.token).thread_stats[thread]
}

fn range_of(memory: *const u8, size: usize) -> Result<core::ops::Range<usize>, MmError> {
    if size == 0 || !(memory as usize).is_multiple_of(GRANULE) || !size.is_multiple_of(GRANULE) {
        return Err(MmError::Misaligned);
    }
    let first = page_of(memory as usize).ok_or(MmError::NotMapped)?;
    Ok(first..first + size / GRANULE)
}

fn in_thread_context() {
    assert!(
        !crate::irq::in_isr(),
        "paging can wait, so it isn't for interrupt handlers"
    );
}

/// Sends pages to the store, as `k_mem_page_out`. Clean pages just go. Pinned ones are an error.
pub fn page_out(memory: *const u8, size: usize) -> Result<(), MmError> {
    in_thread_context();
    for index in range_of(memory, size)? {
        let mut guard = KernelGuard::lock();
        loop {
            let pager = &mut STATE.get(&mut guard.token).pager;
            let page = *pager.page(index);
            match page.state {
                State::Unmapped => return Err(MmError::NotMapped),
                _ if page.pins() > 0 || pager.locked_for_good(index) => return Err(MmError::Pinned),
                State::PagingIn | State::PagingOut => guard = wait(guard),
                State::Resident => {
                    drop(evict(guard, index));
                    break;
                }
                State::Fresh | State::Stored => break,
            }
        }
    }
    Ok(())
}

/// Brings pages into memory, as `k_mem_page_in`. They may go again, if something needs the frames.
pub fn page_in(memory: *const u8, size: usize) -> Result<(), MmError> {
    in_thread_context();
    for index in range_of(memory, size)? {
        resident(index, Kind::Read, Requester::Manager, None).ok_or(MmError::NotMapped)?;
    }
    Ok(())
}

/// A pin says that a page will be accessed, any way it allows, without a fault.
fn pin_page(index: usize) -> Result<(), MmError> {
    let (mut guard, _) = resident(index, Kind::Write, Requester::Manager, None).ok_or(MmError::NotMapped)?;
    // Accessed and written, as both are only noted by faulting on some hardware.
    let page = *STATE.get(&mut guard.token).pager.page(index);
    let entry = <Protection as PageMapper>::read_page(space_of(&page), address_of(index))
        .expect("a resident page has an entry");
    assert!(entry.track.accessed, "paging just made sure of this");
    STATE.get(&mut guard.token).pager.pin(index).map_err(from_page_error)
}

/// Pins all of these or none. If it's none, nobody has to be told anything: those that were pinned for a moment are as
/// any page in memory, on which a CPU that's behind may fault.
fn pin_pages(range: core::ops::Range<usize>) -> Result<(), MmError> {
    for index in range.clone() {
        if let Err(error) = pin_page(index) {
            for undo in range.start..index {
                let mut guard = KernelGuard::lock();
                STATE.get(&mut guard.token).pager.unpin(undo);
            }
            return Err(error);
        }
    }
    Ok(())
}

/// Keeps pages in memory, and keeps them from faulting, until [`unpin`], as `k_mem_pin`.
pub fn pin(memory: *const u8, size: usize) -> Result<(), MmError> {
    in_thread_context();
    pin_pages(range_of(memory, size)?)?;
    // Another CPU can still have what an entry said before it was written to, on hardware that notes that by a fault, or
    // that there was none, by TELL_OF_NEW, from however long ago: paging leaves that to a fault. No more, for these.
    forget_everywhere(&mut KernelGuard::lock());
    Ok(())
}

/// Ends [`pin`], as `k_mem_unpin`. For what was mapped [`MapFlags::LOCK`], this does nothing, as it
/// has nowhere to go.
pub fn unpin(memory: *const u8, size: usize) -> Result<(), MmError> {
    let range = range_of(memory, size)?;
    let mut guard = KernelGuard::lock();
    let pager = &mut STATE.get(&mut guard.token).pager;
    if range.clone().any(|index| pager.page(index).pins() == 0) {
        return Err(MmError::NotMapped);
    }
    for index in range {
        if !pager.locked_for_good(index) {
            pager.unpin(index);
        }
    }
    Ok(())
}

/// Pins the pages of a user's buffer around a moment when the kernel has to reach it with interrupts
/// masked, and no faults allowed. Anything not in a window is left alone, so this is nothing most of the
/// time. Refused for a mapping it can't pin: the caller reports that as a bad buffer.
#[cfg(CONFIG_USERSPACE)]
pub(crate) struct UserPin {
    pages: core::ops::Range<usize>,
}

#[cfg(CONFIG_USERSPACE)]
impl UserPin {
    pub(crate) fn new(addr: usize, len: usize, write: bool) -> Result<Self, hermes_abi::Error> {
        use hermes_abi::Error;
        let Some(first) = page_of(addr) else {
            return Ok(Self { pages: 0..0 });
        };
        let end = addr.checked_add(len).ok_or(Error::BadAddress)?;
        let last = page_of(end.saturating_sub(1).max(addr)).ok_or(Error::BadAddress)?;
        let domain = {
            let mut guard = KernelGuard::lock();
            thread::current_domain(&mut guard).map(|d| d.0)
        };
        let kind = if write { Kind::Write } else { Kind::Read };
        for index in first..=last {
            let pinned = resident(index, kind, Requester::Kernel(domain), None).map(|(mut guard, _)| {
                let result = STATE.get(&mut guard.token).pager.pin(index);
                if result.is_ok() {
                    thread::hold_unstoppable(&mut guard);
                }
                result
            });
            if !matches!(pinned, Some(Ok(()))) {
                drop(Self { pages: first..index });
                return Err(Error::BadAddress);
            }
        }
        Ok(Self { pages: first..last + 1 })
    }

    /// Has this CPU forget what the pages' entries were, once it can't be another any more: with interrupts masked, before
    /// writing to them. The thread can have come from the CPU that brought them up to date, to one that's behind.
    pub(crate) fn on_this_cpu(&self, _guard: &KernelGuard) {
        #[cfg(CONFIG_SMP)]
        for index in self.pages.clone() {
            <Protection as PageMapper>::flush_page(address_of(index));
        }
    }
}

#[cfg(CONFIG_USERSPACE)]
impl Drop for UserPin {
    fn drop(&mut self) {
        for index in self.pages.clone() {
            let mut guard = KernelGuard::lock();
            STATE.get(&mut guard.token).pager.unpin(index);
            thread::release_unstoppable(&mut guard);
        }
    }
}

/// Wakes whoever's waiting for a thread to stop being unstoppable: see [`crate::thread::kill`]. Not
/// switching to them yet, as the caller can be in a critical section, such as on its way to sleep.
pub(crate) fn wake_waiters(guard: &mut KernelGuard) {
    let list = WAITERS.get(&mut guard.token) as *mut WaitList;
    // SAFETY: from a live KCell, with the lock held.
    thread::kernel(guard).wake_all(unsafe { &mut *list });
}

/// Waits for something on a page to finish, for someone who's not working on a page.
pub(crate) fn wait_for_progress(guard: KernelGuard) -> KernelGuard {
    wait(guard)
}
