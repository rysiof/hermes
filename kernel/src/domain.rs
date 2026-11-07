//! Memory domains: what the threads of one user-mode program can reach.
//!
//! A domain is the unit of protection, like a process without a separate address space.
//! Its threads share its regions, including each other's stacks, and it can hold kernel
//! objects only by the handles granted to it. Everything else is out of reach: the kernel's
//! data, devices and other domains fault. Code and read-only data of the image are visible
//! to all, because threads built into the image run from there.

use crate::lock::{KCell, KernelGuard, Token};
use crate::sync::{Event, MsgQueue, Pod, Semaphore, UserQueue};
use crate::thread::CPUS;
use crate::{Arch, Cpu};
use core::cell::UnsafeCell;
use core::ops::Deref;
use core::sync::atomic::{AtomicU16, Ordering};
use hermes_drivers::memprot::{self, MemProtect, Protection};
use hermes_kcore::mem::RegionSet;
pub use hermes_kcore::mem::{Access, Region, RegionError};

const MAX_DOMAINS: usize = hermes_config::MAX_DOMAINS as usize;
const MAX_REGIONS: usize = hermes_config::DOMAIN_MAX_REGIONS as usize;
const MAX_OBJECTS: usize = hermes_config::DOMAIN_MAX_OBJECTS as usize;

/// A domain's number in the kernel's table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DomainId(pub(crate) u16);

/// Why a domain operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DomainError {
    /// All of `CONFIG_MAX_DOMAINS` are in use, or a domain's object table is full.
    NoSlots,
    /// Threads still run in it.
    InUse,
    Region(RegionError),
    /// The memory protection hardware or its page tables can't express this.
    Hardware,
}

/// Something a domain holds a handle to.
#[derive(Clone, Copy)]
pub(crate) enum Object {
    Semaphore(&'static Semaphore),
    Endpoint(u16),
    Event(&'static Event),
    MsgQueue(&'static dyn UserQueue),
    #[cfg(CONFIG_ZBUS)]
    ZbusChannel(&'static dyn crate::zbus::UserChannel),
}

// SAFETY: these objects are designed to be used from any thread.
unsafe impl Send for Object {}

struct State {
    used: bool,
    regions: RegionSet<MAX_REGIONS>,
    threads: u16,
    objects: [Option<Object>; MAX_OBJECTS],
}

impl State {
    const fn new() -> Self {
        Self {
            used: false,
            regions: RegionSet::new(),
            threads: 0,
            objects: [None; MAX_OBJECTS],
        }
    }
}

struct Table {
    domains: [State; MAX_DOMAINS],
    /// The domain each CPU's memory protection has in force, which a kernel thread leaves as it was.
    active: [Option<u16>; CPUS],
}

static TABLE: KCell<Table> = KCell::new(Table {
    domains: [const { State::new() }; MAX_DOMAINS],
    active: [None; CPUS],
});

fn regions_of(state: &State) -> ([Region; MAX_REGIONS], usize) {
    let mut out = [Region::new(0, 0, Access::ReadOnly); MAX_REGIONS];
    let count = state.regions.fill(&mut out);
    (out, count)
}

fn publish(table: &mut Table, index: usize) -> Result<(), DomainError> {
    let (regions, count) = regions_of(&table.domains[index]);
    Protection::update_domain(index as u16, &regions[..count]).map_err(|_| DomainError::Hardware)?;
    // On a page table the old tables have just gone, so a domain in use needs the new ones, here and on
    // every other CPU that's in it, before they can be reused.
    if table.active[Cpu::cpu_id()] == Some(index as u16) {
        Protection::activate(index as u16, &regions[..count]);
    }
    tell_others(table, Some(index as u16));
    Protection::retire();
    Ok(())
}

/// Has every other CPU whose memory protection is in `domain`, or every one at all for `None`, put what's
/// in force now for it in force for itself, and waits until they have. Under the lock. On one CPU there
/// are none.
#[cfg_attr(not(CONFIG_SMP), allow(unused_variables))]
fn tell_others(table: &Table, domain: Option<u16>) {
    #[cfg(CONFIG_SMP)]
    {
        let me = Cpu::cpu_id();
        let online = crate::smp::online_mask();
        let mut others = 0;
        for (cpu, active) in table.active.iter().enumerate() {
            let bit = hermes_kcore::smp::cpu_bit(cpu);
            if cpu != me && online & bit != 0 && (domain.is_none() || *active == domain) {
                others |= bit;
            }
        }
        shootdown::others(others);
    }
}

/// A CPU holding the lock changes a domain's map, or its regions, while another CPU is in that domain:
/// a thread of it running in user mode there, or making a system call, or a kernel thread there after one,
/// which leaves the map as it was. The other CPU is told by an interrupt, and the first waits until it's
/// put the new map in force, which discards what its TLB had of the old, as `MemProtect::reload` says,
/// before the old tables can go: it could be walking them. Zephyr does this for x86 with
/// `z_x86_tlb_ipi`. Waiting with the lock held is safe as long as nothing this needs from another CPU
/// is behind the lock or a masked interrupt, so a CPU spinning for a lock answers as it spins, and an
/// interrupt answers before it takes the lock.
#[cfg(CONFIG_SMP)]
mod shootdown {
    use super::CPUS;
    use crate::{Arch, Cpu};
    use core::sync::atomic::{AtomicU32, Ordering};
    use hermes_drivers::intc::{Controller, Intc};
    use hermes_drivers::memprot::{MemProtect, Protection};
    use hermes_kcore::smp::{CpuMask, cpu_bit};

    /// How many times each CPU has been asked, and how many it's answered.
    static ASKED: [AtomicU32; CPUS] = [const { AtomicU32::new(0) }; CPUS];
    static ANSWERED: [AtomicU32; CPUS] = [const { AtomicU32::new(0) }; CPUS];

    /// Under the lock: asks each of `cpus`, then waits for all of them.
    pub(super) fn others(cpus: CpuMask) {
        let asked = |cpu| cpus & cpu_bit(cpu) != 0;
        for cpu in (0..CPUS).filter(|&cpu| asked(cpu)) {
            // After what the driver published, which this orders before the question.
            ASKED[cpu].fetch_add(1, Ordering::Release);
            Intc::send_ipi(cpu);
        }
        for cpu in (0..CPUS).filter(|&cpu| asked(cpu)) {
            while ANSWERED[cpu].load(Ordering::Acquire) != ASKED[cpu].load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
    }

    /// With interrupts masked, on any CPU but the one asking: answers, if it's been asked.
    pub(crate) fn answer() {
        let me = Cpu::cpu_id();
        let asked = ASKED[me].load(Ordering::Acquire);
        if ANSWERED[me].load(Ordering::Relaxed) != asked {
            Protection::reload();
            ANSWERED[me].store(asked, Ordering::Release);
        }
    }
}

/// Answers a shootdown this CPU's been asked for, if there's one: see `shootdown`. With interrupts masked,
/// without the lock: at the start of each interrupt, and while spinning for a lock.
#[cfg(CONFIG_SMP)]
pub(crate) fn answer_shootdown() {
    shootdown::answer();
}

/// Lets the kernel run code in a range, or stops it, on every CPU: see `MemProtect::set_kernel_executable`.
#[cfg(CONFIG_LOADER)]
pub(crate) fn set_kernel_executable(start: usize, size: usize, executable: bool) -> Result<(), memprot::MemError> {
    let mut guard = KernelGuard::lock();
    let result = Protection::set_kernel_executable(start, size, executable);
    // The kernel's map is in every CPU's, whatever domain it's in.
    tell_others(TABLE.get(&mut guard.token), None);
    Protection::retire();
    result
}

/// Makes a new domain, which starts out with the image's code and read-only data.
pub fn create() -> Result<DomainId, DomainError> {
    let mut guard = KernelGuard::lock();
    let table = TABLE.get(&mut guard.token);
    let index = table.domains.iter().position(|d| !d.used).ok_or(DomainError::NoSlots)?;
    let state = &mut table.domains[index];
    *state = State::new();
    let (start, size) = memprot::image_region();
    state
        .regions
        .add(Region::new(start, size, Access::ReadExecute), memprot::GRANULE)
        .map_err(DomainError::Region)?;
    publish(table, index)?;
    table.domains[index].used = true;
    #[cfg(CONFIG_LOG)]
    crate::log::user::domain_created(&mut guard.token, DomainId(index as u16));
    Ok(DomainId(index as u16))
}

/// Gives a domain's threads access to more memory, in units of `memprot::GRANULE`.
pub fn add_region(id: DomainId, region: Region) -> Result<(), DomainError> {
    let mut guard = KernelGuard::lock();
    let table = TABLE.get(&mut guard.token);
    let state = &mut table.domains[id.0 as usize];
    state
        .regions
        .add(region, memprot::GRANULE)
        .map_err(DomainError::Region)?;
    publish(table, id.0 as usize).inspect_err(|_| {
        table.domains[id.0 as usize].regions.remove(region);
    })
}

/// Takes memory away from a domain whose threads no longer need it.
pub fn remove_region(id: DomainId, region: Region) {
    let mut guard = KernelGuard::lock();
    let table = TABLE.get(&mut guard.token);
    if table.domains[id.0 as usize].regions.remove(region) {
        publish(table, id.0 as usize).expect("removing a region can't need more resources");
    }
}

/// Takes a whole mapping from `hermes::mm` away from a domain, whatever it allowed.
#[cfg(CONFIG_MM)]
pub(crate) fn remove_window_region(domain: u16, start: usize, size: usize) {
    let mut guard = KernelGuard::lock();
    let table = TABLE.get(&mut guard.token);
    for access in [Access::ReadWrite, Access::ReadOnly, Access::ReadExecute] {
        if table.domains[domain as usize]
            .regions
            .remove(Region::new(start, size, access))
        {
            publish(table, domain as usize).expect("removing a region can't need more resources");
            return;
        }
    }
}

/// Changes what a domain may do with a whole mapping from `hermes::mm`, so system calls are held to it.
#[cfg(CONFIG_MM)]
pub(crate) fn change_window_region(domain: u16, start: usize, size: usize, new: Access) {
    let mut guard = KernelGuard::lock();
    let table = TABLE.get(&mut guard.token);
    let state = &mut table.domains[domain as usize];
    for access in [Access::ReadWrite, Access::ReadOnly, Access::ReadExecute] {
        if state.regions.remove(Region::new(start, size, access)) {
            state
                .regions
                .add(Region::new(start, size, new), memprot::GRANULE)
                .expect("there's room for what was just taken out");
            publish(table, domain as usize).expect("no more of a region can't need more resources");
            return;
        }
    }
}

/// Frees a domain that no thread is using. Its handles and page tables go with it.
pub fn destroy(id: DomainId) -> Result<(), DomainError> {
    let mut guard = KernelGuard::lock();
    let table = TABLE.get(&mut guard.token);
    let index = id.0 as usize;
    if table.domains[index].threads != 0 {
        return Err(DomainError::InUse);
    }
    #[cfg(CONFIG_MM)]
    if crate::mm::domain_has_mappings(&mut guard.token, id.0) {
        return Err(DomainError::InUse);
    }
    let table = TABLE.get(&mut guard.token);
    let me = Cpu::cpu_id();
    if table.active[me] == Some(id.0) {
        Protection::deactivate();
        table.active[me] = None;
    }
    Protection::destroy_domain(id.0);
    // Others still in it find it gone, and go to none.
    tell_others(table, Some(id.0));
    Protection::retire();
    for active in &mut table.active {
        if *active == Some(id.0) {
            *active = None;
        }
    }
    table.domains[index] = State::new();
    Ok(())
}

fn grant(id: DomainId, object: Object) -> Result<usize, DomainError> {
    let mut guard = KernelGuard::lock();
    grant_locked(&mut guard.token, id, object)
}

pub(crate) fn grant_locked(token: &mut Token, id: DomainId, object: Object) -> Result<usize, DomainError> {
    let table = TABLE.get(token);
    let objects = &mut table.domains[id.0 as usize].objects;
    // Asking again for the same service gets the same handle, not another slot used up.
    if let Object::Endpoint(endpoint) = object
        && let Some(existing) = objects
            .iter()
            .position(|o| matches!(o, Some(Object::Endpoint(e)) if *e == endpoint))
    {
        return Ok(existing);
    }
    let slot = objects.iter().position(Option::is_none).ok_or(DomainError::NoSlots)?;
    objects[slot] = Some(object);
    Ok(slot)
}

/// Lets a domain use a semaphore. Returns the handle its threads name it by.
pub fn grant_semaphore(id: DomainId, semaphore: &'static Semaphore) -> Result<usize, DomainError> {
    grant(id, Object::Semaphore(semaphore))
}

/// Lets a domain use an event set. Returns the handle its threads name it by.
pub fn grant_event(id: DomainId, event: &'static Event) -> Result<usize, DomainError> {
    grant(id, Object::Event(event))
}

/// Lets a domain use a message queue. Returns the handle its threads name it by. Its messages cross
/// the boundary in both directions, so they have to be something any bytes can be: see [`Pod`].
pub fn grant_msgq<T: Pod, const N: usize>(id: DomainId, queue: &'static MsgQueue<T, N>) -> Result<usize, DomainError> {
    const {
        assert!(
            size_of::<T>() <= hermes_config::USER_MSGQ_MAX_SIZE as usize,
            "too big for a kernel stack: see CONFIG_USER_MSGQ_MAX_SIZE"
        )
    };
    grant(id, Object::MsgQueue(queue))
}

/// Lets a domain publish to and read a zbus channel. Returns the handle its threads name it by. As
/// with a queue, messages cross the boundary both ways, so they have to be [`Pod`]. Its validator
/// and observers run in the kernel, on the caller's kernel stack, for all that a user thread published.
#[cfg(CONFIG_ZBUS)]
pub fn grant_zbus<T: Pod, const R: usize>(
    id: DomainId,
    channel: &'static crate::zbus::Channel<T, R>,
) -> Result<usize, DomainError> {
    const {
        assert!(
            size_of::<T>() <= hermes_config::USER_MSGQ_MAX_SIZE as usize,
            "too big for a kernel stack: see CONFIG_USER_MSGQ_MAX_SIZE"
        )
    };
    grant(id, Object::ZbusChannel(channel))
}

/// Takes back every handle to an endpoint, when its service has gone.
#[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
pub(crate) fn revoke_endpoint(token: &mut Token, endpoint: u16) {
    for state in &mut TABLE.get(token).domains {
        for object in &mut state.objects {
            if matches!(object, Some(Object::Endpoint(e)) if *e == endpoint) {
                *object = None;
            }
        }
    }
}

pub(crate) fn object(token: &mut Token, id: DomainId, handle: usize) -> Option<Object> {
    TABLE.get(token).domains[id.0 as usize]
        .objects
        .get(handle)
        .copied()
        .flatten()
}

/// True if a domain's threads may access all of a buffer.
pub(crate) fn allows(token: &mut Token, id: DomainId, addr: usize, len: usize, write: bool) -> bool {
    TABLE.get(token).domains[id.0 as usize].regions.allows(addr, len, write)
}

pub(crate) fn thread_started(token: &mut Token, id: DomainId) {
    TABLE.get(token).domains[id.0 as usize].threads += 1;
}

pub(crate) fn thread_ended(token: &mut Token, id: DomainId, own_stack: Option<Region>) {
    let table = TABLE.get(token);
    let state = &mut table.domains[id.0 as usize];
    state.threads -= 1;
    if let Some(stack) = own_stack
        && state.regions.remove(stack)
    {
        publish(table, id.0 as usize).expect("removing a region can't need more resources");
    }
}

/// Runs in the switch to a user thread, with the lock held.
pub(crate) fn activate(token: &mut Token, id: DomainId) {
    let table = TABLE.get(token);
    let active = &mut table.active[Cpu::cpu_id()];
    if *active != Some(id.0) {
        let (regions, count) = regions_of(&table.domains[id.0 as usize]);
        Protection::activate(id.0, &regions[..count]);
        *active = Some(id.0);
    }
}

/// A domain declared in a static, created when it's first needed.
pub struct MemDomain {
    id: AtomicU16,
}

const NOT_CREATED: u16 = u16::MAX;

impl MemDomain {
    pub const fn new() -> Self {
        Self {
            id: AtomicU16::new(NOT_CREATED),
        }
    }

    pub fn id(&self) -> DomainId {
        let _guard = KernelGuard::lock();
        match self.id.load(Ordering::Relaxed) {
            NOT_CREATED => {
                let id = create().expect("CONFIG_MAX_DOMAINS exceeded");
                self.id.store(id.0, Ordering::Relaxed);
                id
            }
            id => DomainId(id),
        }
    }

    pub fn add_region(&self, region: Region) -> Result<(), DomainError> {
        add_region(self.id(), region)
    }

    /// Gives this domain's threads the memory of a [`UserData`] or similar.
    pub fn add_data<T>(&self, data: &'static UserData<T>) -> Result<(), DomainError> {
        self.add_region(data.region())
    }

    pub fn grant_semaphore(&self, semaphore: &'static Semaphore) -> Result<usize, DomainError> {
        grant_semaphore(self.id(), semaphore)
    }

    pub fn grant_event(&self, event: &'static Event) -> Result<usize, DomainError> {
        grant_event(self.id(), event)
    }

    pub fn grant_msgq<T: Pod, const N: usize>(&self, queue: &'static MsgQueue<T, N>) -> Result<usize, DomainError> {
        grant_msgq(self.id(), queue)
    }

    #[cfg(CONFIG_ZBUS)]
    pub fn grant_zbus<T: Pod, const R: usize>(
        &self,
        channel: &'static crate::zbus::Channel<T, R>,
    ) -> Result<usize, DomainError> {
        grant_zbus(self.id(), channel)
    }
}

impl Default for MemDomain {
    fn default() -> Self {
        Self::new()
    }
}

/// A static that user mode can reach, once it's added to a domain. It takes up whole pages,
/// so nothing else ends up exposed alongside it.
#[repr(align(4096))]
pub struct UserData<T>(T);

impl<T> UserData<T> {
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    pub fn region(&'static self) -> Region {
        Region::new(
            core::ptr::from_ref(&self.0) as usize,
            size_of::<Self>(),
            Access::ReadWrite,
        )
    }
}

impl<T> Deref for UserData<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// A user thread's stack. It takes up whole pages, with no access either side of it unless
/// a domain has been given that, so an overflow faults.
#[repr(align(4096))]
pub struct UserStack<const N: usize>(UnsafeCell<[u8; N]>);

// SAFETY: only the thread using it touches it.
unsafe impl<const N: usize> Sync for UserStack<N> {}

impl<const N: usize> UserStack<N> {
    pub const fn new() -> Self {
        assert!(N.is_multiple_of(memprot::GRANULE), "a user stack must be whole pages");
        Self(UnsafeCell::new([0; N]))
    }

    pub fn region(&'static self) -> (*mut u8, usize) {
        (self.0.get().cast(), N)
    }
}

impl<const N: usize> Default for UserStack<N> {
    fn default() -> Self {
        Self::new()
    }
}
