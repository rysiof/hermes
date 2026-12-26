//! Threads, scheduling and blocking.

use crate::lock::{KCell, KernelGuard};
use crate::sync::Mutex;
use crate::time::Timeout;
use crate::{Arch, Cpu};
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU16, Ordering};
use hermes_arch_api::Context;
use hermes_config::{MAX_THREADS, NUM_COOP_PRIORITIES, NUM_PRIORITIES};
use hermes_drivers::timer::{SysTimer, Timer};
use hermes_kcore::device::InitLevel;
use hermes_kcore::list::{IdList, Links};
use hermes_kcore::metairq::{Held, Leaving};
#[cfg(not(CONFIG_SMP))]
use hermes_kcore::preempt::{self, next_thread_metairq};
#[cfg(any(CONFIG_SCHED_BITMAP, CONFIG_SCHED_EDF, CONFIG_SCHED_FIFO))]
use hermes_kcore::sched;
use hermes_kcore::sched::Scheduler;
#[cfg(CONFIG_SCHED_CPU_MASK)]
pub use hermes_kcore::smp::CpuMask;
#[cfg(CONFIG_SMP)]
use hermes_kcore::smp::{CpuState, SliceClock, cpus_to_kick, decide};
use hermes_kcore::timeout::{TimeoutId, TimeoutQueue};
use hermes_kcore::{Instant, Priority, ThreadId, ThreadParams};

#[cfg(CONFIG_DYNAMIC_THREAD)]
pub mod dynamic;
mod introspect;
#[cfg(CONFIG_THREAD_LOCAL_VALUES)]
pub mod local;
#[cfg(CONFIG_TIMESLICING_POLICY)]
pub mod slice;

#[cfg(any(
    CONFIG_INIT_STACKS,
    CONFIG_THREAD_NAME,
    CONFIG_THREAD_RUNTIME_STATS,
    CONFIG_THREAD_STACK_INFO
))]
pub use introspect::*;

const THREADS: usize = MAX_THREADS as usize;
/// How many CPUs there can be, which without `CONFIG_SMP` is the one that's here.
pub(crate) const CPUS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;
const _: () = assert!(
    THREADS > CPUS,
    "CONFIG_MAX_THREADS has no room for an idle thread on each CPU and main"
);
#[cfg(CONFIG_SCHED_BITMAP)]
const LEVELS: usize = NUM_PRIORITIES as usize;

#[cfg(CONFIG_WORKQUEUE)]
const DELAY_SLOTS: usize = hermes_config::MAX_DELAYABLE_WORK as usize;
#[cfg(not(CONFIG_WORKQUEUE))]
const DELAY_SLOTS: usize = 0;
const TIMER_SLOTS: usize = hermes_config::MAX_TIMERS as usize;
const TIMEOUT_SLOTS: usize = THREADS + DELAY_SLOTS + TIMER_SLOTS;

#[cfg(CONFIG_SCHED_BITMAP)]
type ActiveScheduler = sched::Bitmap<THREADS, LEVELS>;
#[cfg(CONFIG_SCHED_BITMAP)]
const fn new_scheduler() -> ActiveScheduler {
    sched::Bitmap::new(hermes_config::TIMESLICE_TICKS)
}

#[cfg(CONFIG_SCHED_FIFO)]
type ActiveScheduler = sched::Fifo<THREADS>;
#[cfg(CONFIG_SCHED_FIFO)]
const fn new_scheduler() -> ActiveScheduler {
    sched::Fifo::new()
}

#[cfg(CONFIG_SCHED_EDF)]
type ActiveScheduler = sched::Edf<THREADS>;
#[cfg(CONFIG_SCHED_EDF)]
const fn new_scheduler() -> ActiveScheduler {
    sched::Edf::new()
}

/// Lowest priority, reserved for the idle thread.
pub const IDLE_PRIORITY: Priority = (NUM_PRIORITIES - 1) as Priority;

/// Priorities below this are meta-IRQ threads': see `hermes_kcore::metairq`. A scheduler that ignores
/// priorities has none.
#[cfg(not(CONFIG_SCHED_FIFO))]
const METAIRQ: Priority = hermes_config::NUM_METAIRQ_PRIORITIES as Priority;
#[cfg(CONFIG_SCHED_FIFO)]
const METAIRQ: Priority = 0;
const _: () = assert!(
    METAIRQ as i64 <= NUM_COOP_PRIORITIES as i64,
    "CONFIG_NUM_METAIRQ_PRIORITIES has to be inside the cooperative priorities, CONFIG_NUM_COOP_PRIORITIES"
);

fn is_metairq(params: ThreadParams) -> bool {
    hermes_kcore::metairq::is_metairq(params.priority, METAIRQ)
}

/// A one-shot timer tick while threads share a level.
#[cfg(all(CONFIG_SCHED_BITMAP, not(CONFIG_TIMESLICING_POLICY)))]
const SLICE_ALARM_TICKS: u64 = hermes_config::TIMESLICE_TICKS as u64;
#[cfg(not(CONFIG_SCHED_BITMAP))]
const SLICE_ALARM_TICKS: u64 = 0;

/// Why a blocking call came back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WaitError {
    /// `Timeout::NoWait` and the resource wasn't available.
    WouldBlock,
    /// The timeout expired first.
    TimedOut,
}

/// How a thread finished.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThreadEnd {
    /// It returned, or called exit, with this code.
    Exited(usize),
    /// User mode did something it may not.
    Faulted { cause: usize, address: usize },
    /// Another thread ended it.
    Killed,
}

/// Where a user thread goes, and with what.
#[cfg(CONFIG_USERSPACE)]
#[derive(Clone, Copy)]
pub struct UserEntry {
    pub pc: usize,
    pub arg: usize,
    pub sp: usize,
    pub domain: crate::domain::DomainId,
    /// A stack that was added to the domain just for this thread, and leaves with it.
    pub own_stack: Option<crate::domain::Region>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// It could run, but has been told not to.
    Suspended,
    Free,
    Ready,
    Blocked,
    Exited,
}

/// What a blocked thread and the object it waits on have to say to each other. The meaning is
/// the object's own, whether that's where to put a message or which events to look for.
#[derive(Clone, Copy)]
pub(crate) struct WaitData {
    pub ptr: usize,
    pub a: u32,
    pub b: u32,
}

impl WaitData {
    pub(crate) const NONE: Self = Self { ptr: 0, a: 0, b: 0 };
}

/// A wait list a blocked thread is on, needed to take it off again on timeout.
#[derive(Clone, Copy)]
struct WaitOn(*const WaitList);

#[derive(Clone, Copy)]
struct Slot {
    /// A page is on its way somewhere for this thread, or it holds a pin for just a moment, so
    /// something would be left in the middle if it was stopped now.
    #[cfg(CONFIG_DEMAND_PAGING)]
    unstoppable: u8,
    /// It's in the middle of filling or writing out a page, where another page fault could never end.
    #[cfg(CONFIG_DEMAND_PAGING)]
    paging: bool,
    state: State,
    params: ThreadParams,
    base_priority: Priority,
    /// Told not to run. A thread that's waiting finishes waiting, and it's only then this takes effect.
    suspended: bool,
    wait_on: Option<WaitOn>,
    timed_out: bool,
    wait_data: WaitData,
    /// The mutex this thread is waiting for, if that's what it's waiting for.
    blocked_on: Option<&'static Mutex>,
    /// The first of the mutexes this thread holds, each of which links to the next.
    held: Option<&'static Mutex>,
    entry: Option<fn()>,
    stack_bottom: usize,
    end: Option<ThreadEnd>,
    #[cfg(CONFIG_USERSPACE)]
    user: Option<UserEntry>,
    #[cfg(CONFIG_USERSPACE)]
    kernel_sp: usize,
    /// How many `sched_lock`s it holds, as of when it last left a CPU: Zephyr keeps the count on the thread,
    /// so that a thread suspended or ended while it holds it takes it with it.
    sched_lock: u32,
    /// How deep in the kernel lock it was when it last left a CPU: it gets that back with the next.
    #[cfg(CONFIG_SMP)]
    lock_depth: u32,
    /// Which CPUs it may run on.
    #[cfg(CONFIG_SCHED_CPU_MASK)]
    cpu_mask: CpuMask,
    #[cfg(CONFIG_THREAD_NAME)]
    name: introspect::ThreadName,
    #[cfg(CONFIG_THREAD_STACK_INFO)]
    stack_size: usize,
    #[cfg(CONFIG_THREAD_RUNTIME_STATS)]
    usage: hermes_kcore::thread_usage::Usage,
    /// Which of all the threads ever started on this slot this is, for [`local::ThreadLocal`].
    #[cfg(CONFIG_THREAD_LOCAL_VALUES)]
    generation: u32,
}

impl Slot {
    const fn new() -> Self {
        Self {
            #[cfg(CONFIG_DEMAND_PAGING)]
            unstoppable: 0,
            #[cfg(CONFIG_DEMAND_PAGING)]
            paging: false,
            state: State::Free,
            params: ThreadParams::priority(0),
            base_priority: 0,
            suspended: false,
            wait_on: None,
            timed_out: false,
            wait_data: WaitData::NONE,
            blocked_on: None,
            held: None,
            entry: None,
            stack_bottom: 0,
            end: None,
            #[cfg(CONFIG_USERSPACE)]
            user: None,
            #[cfg(CONFIG_USERSPACE)]
            kernel_sp: 0,
            sched_lock: 0,
            #[cfg(CONFIG_SMP)]
            lock_depth: 0,
            #[cfg(CONFIG_SCHED_CPU_MASK)]
            cpu_mask: hermes_kcore::smp::ALL_CPUS,
            #[cfg(CONFIG_THREAD_NAME)]
            name: introspect::ThreadName::EMPTY,
            #[cfg(CONFIG_THREAD_STACK_INFO)]
            stack_size: 0,
            #[cfg(CONFIG_THREAD_RUNTIME_STATS)]
            usage: hermes_kcore::thread_usage::Usage::new(),
            #[cfg(CONFIG_THREAD_LOCAL_VALUES)]
            generation: 0,
        }
    }
}

/// What the kernel knows of one CPU.
#[derive(Clone, Copy)]
struct PerCpu {
    current: Option<ThreadId>,
    sched_lock: u32,
    /// The current thread asked to give way, regardless of preemption rules.
    yielding: bool,
    last_tick: u64,
    #[cfg(CONFIG_SMP)]
    slice: SliceClock,
    /// How long a slice the thread on this CPU has, 0 for none, as it was given when it came on.
    #[cfg(CONFIG_SMP)]
    slice_ticks: u32,
    /// The thread a meta-IRQ took this CPU from, which it goes back to.
    metairq: Held,
}

impl PerCpu {
    const fn new() -> Self {
        Self {
            current: None,
            sched_lock: 0,
            yielding: false,
            metairq: Held::new(),
            last_tick: 0,
            #[cfg(CONFIG_SMP)]
            slice: SliceClock::new(0),
            #[cfg(CONFIG_SMP)]
            slice_ticks: 0,
        }
    }
}

const STACK_CANARY: usize = 0x5aa5_c33c_u32 as usize;

pub(crate) struct Kernel {
    sched: ActiveScheduler,
    timeouts: TimeoutQueue<TIMEOUT_SLOTS>,
    wait_links: Links<THREADS>,
    slots: [Slot; THREADS],
    cpus: [PerCpu; CPUS],
    next_free: u16,
    alarm: u64,
    /// What the boot CPU's timer is really set to, which only that CPU can change.
    #[cfg(CONFIG_SMP)]
    armed: u64,
    /// Something's changed that another CPU may need to know about, which it's told of when the
    /// kernel lock goes: see `before_unlock`.
    #[cfg(CONFIG_SMP)]
    choices_changed: bool,
    #[cfg(CONFIG_TIMESLICING_POLICY)]
    slices: slice::Slices,
    #[cfg(CONFIG_THREAD_LOCAL_VALUES)]
    threads_started: u32,
}

/// Every switch needs raw pointers to both contexts, so they sit outside `Kernel`
/// and are only touched by the port, with interrupts masked.
struct Contexts(UnsafeCell<[Context; THREADS + CPUS]>);

// SAFETY: only accessed with the kernel lock held, which a switch keeps until it's finished with them.
unsafe impl Sync for Contexts {}

static CONTEXTS: Contexts = Contexts(UnsafeCell::new([Context::empty(); THREADS + CPUS]));

/// Where a CPU's boot flow's own context is "saved" on its one and only switch away.
const BOOT_CONTEXT: usize = THREADS;

fn context_of(index: usize) -> *mut Context {
    // SAFETY: stays in bounds; no reference is formed.
    unsafe { CONTEXTS.0.get().cast::<Context>().add(index) }
}

static KERNEL: KCell<Kernel> = KCell::new(Kernel {
    sched: new_scheduler(),
    timeouts: TimeoutQueue::new(),
    wait_links: Links::new(),
    slots: [Slot::new(); THREADS],
    cpus: [PerCpu::new(); CPUS],
    next_free: 0,
    alarm: u64::MAX,
    #[cfg(CONFIG_SMP)]
    armed: u64::MAX,
    #[cfg(CONFIG_SMP)]
    choices_changed: false,
    #[cfg(CONFIG_TIMESLICING_POLICY)]
    slices: slice::Slices::new(),
    #[cfg(CONFIG_THREAD_LOCAL_VALUES)]
    threads_started: 0,
});

// SAFETY: the raw wait-list pointers in `Kernel` are only used under the lock and
// point at statics.
unsafe impl Send for Kernel {}

pub(crate) fn kernel(guard: &mut KernelGuard) -> &mut Kernel {
    KERNEL.get(&mut guard.token)
}

impl Kernel {
    fn timeout_id(id: ThreadId) -> TimeoutId {
        TimeoutId(id.0)
    }

    /// This CPU's part. A thread could be anywhere by the time it looks again without the lock.
    fn cpu(&mut self) -> &mut PerCpu {
        &mut self.cpus[Cpu::cpu_id()]
    }

    /// Whether a thread that's ended is still on a CPU, with its stack and its slot in use: another CPU, until it
    /// has heard, or this one, in an interrupt that came in on it. That can have ended it, or have come after it
    /// ended itself, before the switch: on Cortex-M the switch is an exception that any interrupt goes before.
    /// Nothing but that CPU can touch what it's using until it's been switched away from, in `hermes_pick_switch`.
    fn still_leaving(&self, id: ThreadId) -> bool {
        self.slots[id.index()].state == State::Exited && self.cpus.iter().any(|cpu| cpu.current == Some(id))
    }

    /// Whether a thread has ended and left, so its stack and its slot can go to another.
    fn has_left(&self, id: ThreadId) -> bool {
        self.slots[id.index()].state == State::Exited && !self.still_leaving(id)
    }

    fn current_or_none(&self) -> Option<ThreadId> {
        self.cpus[Cpu::cpu_id()].current
    }

    pub(crate) fn current(&self) -> ThreadId {
        self.current_or_none().expect("no thread is running yet")
    }

    /// Whether the thread running here has been ended from another CPU and is only waiting for the
    /// interrupt that says so: it was holding a spinlock as it took the kernel lock, so
    /// [`leave_if_ended`] let it go on. It's off every queue, so what it does to itself is undone
    /// rather than done, and it leaves once the spinlock goes.
    fn current_ended(&self) -> bool {
        #[cfg(CONFIG_SMP)]
        if let Some(id) = self.current_or_none() {
            return self.slots[id.index()].state == State::Exited;
        }
        false
    }

    /// Other CPUs may want to look at their choice of thread again.
    fn choices_changed(&mut self) {
        #[cfg(CONFIG_SMP)]
        {
            self.choices_changed = true;
        }
    }

    fn allocate(&mut self) -> ThreadId {
        for offset in 0..THREADS as u16 {
            let index = (self.next_free + offset) % THREADS as u16;
            if self.slots[index as usize].state == State::Free {
                self.next_free = (index + 1) % THREADS as u16;
                return ThreadId(index);
            }
        }
        panic!("CONFIG_MAX_THREADS exceeded");
    }

    fn make_ready(&mut self, id: ThreadId) {
        let slot = &mut self.slots[id.index()];
        if slot.suspended {
            slot.state = State::Suspended;
            return;
        }
        slot.state = State::Ready;
        let params = slot.params;
        self.sched.insert(id, params);
        self.choices_changed();
    }

    /// Takes the current thread out of the run queue and, if it's waiting on
    /// something, puts it on that wait list with a timeout.
    fn block_current(&mut self, list: Option<&mut WaitList>, timeout: Timeout) {
        crate::sync::assert_no_spinlock_held();
        if self.current_ended() {
            return;
        }
        let id = self.current();
        self.sched.remove(id);
        // It has given up the CPU, even if it's woken before the switch happens, as can
        // occur on ports that defer the switch itself. It goes behind whoever is waiting.
        self.cpu().yielding = true;
        let slot = &mut self.slots[id.index()];
        slot.state = State::Blocked;
        slot.timed_out = false;
        slot.wait_on = None;
        if let Some(list) = list {
            slot.wait_on = Some(WaitOn(list));
            let priority = slot.params.priority;
            let slots = &self.slots;
            list.0.insert_ordered(&mut self.wait_links, id, |other| {
                slots[other.index()].params.priority > priority
            });
        }
        if let Timeout::Ticks(ticks) = timeout {
            let deadline = SysTimer::now().saturating_add(ticks.max(1));
            self.timeouts.arm(Self::timeout_id(id), deadline);
            self.program_alarm();
        }
    }

    /// Readies a blocked thread, cancelling its timeout. Doesn't touch any wait list.
    fn unblock(&mut self, id: ThreadId) {
        self.timeouts.cancel(Self::timeout_id(id));
        let slot = &mut self.slots[id.index()];
        slot.wait_on = None;
        slot.blocked_on = None;
        self.make_ready(id);
    }

    /// Wakes the most urgent waiter on `list`, if any.
    pub(crate) fn wake_one(&mut self, list: &mut WaitList) -> Option<ThreadId> {
        let id = list.0.pop_front(&mut self.wait_links)?;
        self.unblock(id);
        Some(id)
    }

    /// Wakes every waiter on `list`, and says how many there were.
    pub(crate) fn wake_all(&mut self, list: &mut WaitList) -> usize {
        let mut count = 0;
        while self.wake_one(list).is_some() {
            count += 1;
        }
        count
    }

    /// Wakes a particular waiter, which must be on `list`.
    pub(crate) fn wake_waiter(&mut self, list: &mut WaitList, id: ThreadId) {
        list.0.remove(&mut self.wait_links, id);
        self.unblock(id);
    }

    /// Ends a poll, if the thread hasn't already been woken by its timeout and not got to clear up.
    #[cfg(CONFIG_POLL)]
    pub(crate) fn wake_poller(&mut self, id: ThreadId) {
        if self.slots[id.index()].state == State::Blocked {
            self.unblock(id);
        }
    }

    /// The most urgent waiter on a list, left where it is.
    pub(crate) fn first_waiter(&self, list: &WaitList) -> Option<ThreadId> {
        list.0.head()
    }

    /// The waiter behind this one, on whatever list it's on.
    pub(crate) fn next_waiter(&self, id: ThreadId) -> Option<ThreadId> {
        self.wait_links.next(id)
    }

    pub(crate) fn wait_data(&self, id: ThreadId) -> WaitData {
        self.slots[id.index()].wait_data
    }

    pub(crate) fn set_wait_data(&mut self, id: ThreadId, data: WaitData) {
        self.slots[id.index()].wait_data = data;
    }

    /// A thread's timeout ran out: take it off whatever it waits on and ready it. If that was
    /// a mutex, its holder may no longer deserve the priority, so the caller is told which.
    fn expire_thread(&mut self, id: ThreadId) -> Option<&'static Mutex> {
        let mutex = self.slots[id.index()].blocked_on;
        if let Some(WaitOn(list)) = self.slots[id.index()].wait_on {
            // SAFETY: wait lists live in statics, and we hold the kernel lock. This is
            // the only reference to the list while it's alive.
            let list = unsafe { &mut *list.cast_mut() };
            list.0.remove(&mut self.wait_links, id);
            self.slots[id.index()].timed_out = true;
        }
        self.unblock(id);
        mutex
    }

    // Delayable work's, so only with work queues: the safety profile has none.
    #[cfg(CONFIG_WORKQUEUE)]
    pub(crate) fn arm_timeout(&mut self, slot: usize, ticks: u64) {
        let deadline = SysTimer::now() + ticks.max(1);
        self.timeouts.arm(TimeoutId((THREADS + slot) as u16), deadline);
        self.program_alarm();
    }

    /// Blocks the current thread until `tick`, by when rather than how long, so that a loop sleeping
    /// until each of a series of ticks doesn't drift by the time it takes to get to each.
    fn block_current_until(&mut self, tick: u64) {
        if self.current_ended() {
            return;
        }
        let id = self.current();
        self.block_current(None, Timeout::Forever);
        self.timeouts.arm(Self::timeout_id(id), tick);
        self.program_alarm();
    }

    #[cfg(CONFIG_WORKQUEUE)]
    pub(crate) fn cancel_timeout(&mut self, slot: usize) -> bool {
        self.timeouts.cancel(TimeoutId((THREADS + slot) as u16))
    }

    fn timer_timeout_id(slot: usize) -> TimeoutId {
        TimeoutId((THREADS + DELAY_SLOTS + slot) as u16)
    }

    /// Arms a kernel timer, by when rather than how long, so that a periodic one doesn't drift.
    pub(crate) fn arm_timer_at(&mut self, slot: usize, deadline: u64) {
        self.timeouts.arm(Self::timer_timeout_id(slot), deadline);
        self.program_alarm();
    }

    pub(crate) fn cancel_timer(&mut self, slot: usize) {
        self.timeouts.cancel(Self::timer_timeout_id(slot));
    }

    #[cfg(CONFIG_WORKQUEUE)]
    pub(crate) fn timeout_armed(&self, slot: usize) -> bool {
        self.timeouts.is_pending(TimeoutId((THREADS + slot) as u16))
    }

    fn program_alarm(&mut self) {
        let now = SysTimer::now();
        #[cfg(all(CONFIG_TIMESLICING_POLICY, not(CONFIG_SMP)))]
        let slice_alarm_ticks = u64::from(self.sched.running_slice());
        // Each CPU's thread has a slice of its own, and the shortest is how often to look.
        #[cfg(all(CONFIG_TIMESLICING_POLICY, CONFIG_SMP))]
        let slice_alarm_ticks = u64::from(
            self.cpus
                .iter()
                .filter(|cpu| cpu.current.is_some_and(|id| id.index() >= CPUS) && cpu.slice_ticks > 0)
                .map(|cpu| cpu.slice_ticks)
                .min()
                .unwrap_or(0),
        );
        #[cfg(not(CONFIG_TIMESLICING_POLICY))]
        let slice_alarm_ticks = SLICE_ALARM_TICKS;
        // An idle thread has no slice to end, so a CPU with nothing else to do needn't hear about one.
        let limit = if slice_alarm_ticks > 0 && self.any_slice_running() {
            slice_alarm_ticks
        } else {
            // Tickless, nothing else: each timer keeps whatever interrupts it needs to keep count.
            u64::MAX
        };
        // Otherwise every tick, as a periodic timer would.
        #[cfg(not(CONFIG_TICKLESS_KERNEL))]
        let limit = limit.min(1);
        let alarm = self
            .timeouts
            .next_deadline()
            .unwrap_or(u64::MAX)
            .min(now.saturating_add(limit));
        self.alarm = alarm;
        // The timer belongs to the boot CPU. Any other asks it, if this is sooner: see `before_unlock`.
        #[cfg(CONFIG_SMP)]
        if Cpu::cpu_id() != 0 {
            return;
        }
        #[cfg(CONFIG_SMP)]
        {
            self.armed = alarm;
        }
        SysTimer::set_alarm(alarm);
    }

    /// Whether any CPU is running a thread rather than its idle thread, which is what a time slice
    /// could end. The idle threads have the first slots.
    fn any_slice_running(&self) -> bool {
        self.cpus
            .iter()
            .any(|cpu| cpu.current.is_some_and(|id| id.index() >= CPUS))
    }

    /// Accounts elapsed time to the current thread, after timeouts have been handled.
    #[cfg(not(CONFIG_SMP))]
    fn finish_tick(&mut self, now: u64) {
        // Tickless, an idle CPU can go longer than 32 bits of ticks between interrupts.
        let elapsed = now.saturating_sub(self.cpu().last_tick).min(u32::MAX.into()) as u32;
        self.cpu().last_tick = now;
        if let Some(current) = self.current_or_none() {
            let slot = &self.slots[current.index()];
            let preemptible = slot.params.priority >= NUM_COOP_PRIORITIES as Priority && self.cpu_sched_lock() == 0;
            if slot.state == State::Ready && preemptible && self.sched.on_tick(current, elapsed) {
                self.sched.rotate(current);
                self.cpu().yielding = true;
                #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
                self.slices.note_expired(current);
            }
        }
        self.program_alarm();
    }

    #[cfg(not(CONFIG_SMP))]
    fn cpu_sched_lock(&self) -> u32 {
        self.cpus[Cpu::cpu_id()].sched_lock
    }

    /// As above, for what's on every CPU, as this is the only timer there is. A CPU that has run out
    /// of slice hears about it from `before_unlock`, if there's anything for it to go to. Each CPU's thread
    /// has the length of slice it was given as it came on, which with `TIMESLICING_POLICY` is its own.
    #[cfg(CONFIG_SMP)]
    fn finish_tick(&mut self, now: u64) {
        for cpu in 0..CPUS {
            let ticks = self.cpus[cpu].slice_ticks;
            let elapsed = now.saturating_sub(self.cpus[cpu].last_tick).min(u32::MAX.into()) as u32;
            self.cpus[cpu].last_tick = now;
            let Some(current) = self.cpus[cpu].current else {
                continue;
            };
            let slot = &self.slots[current.index()];
            let preemptible = slot.params.priority >= NUM_COOP_PRIORITIES as Priority && self.cpus[cpu].sched_lock == 0;
            if slot.state != State::Ready || !preemptible || current.index() < CPUS {
                continue;
            }
            if !self.sched.has_peers(current) {
                self.cpus[cpu].slice.restart(ticks);
            } else if self.cpus[cpu].slice.charge(elapsed, ticks) {
                self.sched.rotate(current);
                self.cpus[cpu].yielding = true;
                self.choices_changed();
                #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
                self.slices.note_expired(current);
            }
        }
        self.program_alarm();
    }

    /// Whether a thread may run on a CPU. An idle thread only ever runs on its own, which is the one
    /// its slot's number says.
    #[cfg(CONFIG_SMP)]
    fn allowed_on(&self, id: ThreadId, cpu: usize) -> bool {
        if id.index() < CPUS {
            return id.index() == cpu;
        }
        #[cfg(CONFIG_SCHED_CPU_MASK)]
        return self.slots[id.index()].cpu_mask & hermes_kcore::smp::cpu_bit(cpu) != 0;
        #[cfg(not(CONFIG_SCHED_CPU_MASK))]
        true
    }

    #[cfg(CONFIG_SMP)]
    fn cpu_states(&self) -> [CpuState; CPUS] {
        core::array::from_fn(|cpu| {
            let per_cpu = &self.cpus[cpu];
            let mut state = CpuState {
                current: per_cpu.current,
                yielding: per_cpu.yielding,
                ..CpuState::new()
            };
            if let Some(id) = per_cpu.current {
                let slot = &self.slots[id.index()];
                state.runnable = slot.state == State::Ready && self.allowed_on(id, cpu);
                state.preemptible = slot.params.priority >= NUM_COOP_PRIORITIES as Priority && per_cpu.sched_lock == 0;
                state.idle = id.index() < CPUS;
            }
            state.held = per_cpu
                .metairq
                .thread()
                .filter(|&id| self.slots[id.index()].state == State::Ready && self.allowed_on(id, cpu));
            state
        })
    }

    /// What this CPU should move to, if anything.
    #[cfg(CONFIG_SMP)]
    fn choose(&self, cpu: usize) -> Option<ThreadId> {
        decide(
            &self.sched,
            &self.cpu_states(),
            cpu,
            |id| self.allowed_on(id, cpu),
            |id| self.slots[id.index()].params,
            METAIRQ,
        )
    }

    /// The thread a meta-IRQ took this CPU from is owed it before `best`, unless that's a meta-IRQ too.
    #[cfg(not(CONFIG_SMP))]
    fn recover_metairq(&mut self, best: Option<ThreadId>) -> Option<ThreadId> {
        let best_is_metairq = best.is_some_and(|id| is_metairq(self.slots[id.index()].params));
        let slots = &self.slots;
        self.cpus[Cpu::cpu_id()]
            .metairq
            .recover(best, best_is_metairq, |id| slots[id.index()].state == State::Ready)
    }

    /// This CPU is going from `from` to `next`: a meta-IRQ that takes it from a thread that could otherwise
    /// have kept it owes that a return, and anything else coming in pays it. A thread run anywhere is owed
    /// nothing any more by any other CPU.
    fn note_switch(&mut self, from: Option<ThreadId>, next: ThreadId) {
        if METAIRQ == 0 {
            return;
        }
        let me = Cpu::cpu_id();
        let leaving = from
            .filter(|id| self.slots[id.index()].state == State::Ready)
            .map(|id| {
                let params = self.slots[id.index()].params;
                Leaving {
                    id,
                    preemptible: params.priority >= NUM_COOP_PRIORITIES as Priority && self.cpus[me].sched_lock == 0,
                    metairq: is_metairq(params),
                }
            });
        let next_is_metairq = is_metairq(self.slots[next.index()].params);
        for cpu in &mut self.cpus {
            cpu.metairq.forget(next);
        }
        self.cpus[me].metairq.on_switch(leaving, next_is_metairq);
    }

    /// A thread is suspended or finished: nobody owes it a return.
    fn forget_metairq(&mut self, id: ThreadId) {
        for cpu in &mut self.cpus {
            cpu.metairq.forget(id);
        }
    }

    /// Whether a thread is on a CPU other than this one, where it can be in the middle of anything,
    /// even if it's finished as far as the rest of the kernel is concerned.
    #[cfg(CONFIG_SMP)]
    fn on_other_cpu(&self, id: ThreadId) -> bool {
        let me = Cpu::cpu_id();
        (0..CPUS).any(|cpu| cpu != me && self.cpus[cpu].current == Some(id))
    }

    /// Changes a thread's effective priority, keeping its place right wherever it's queued. A
    /// wait list stays in order, because the next thread woken and the next inheritance both go
    /// by it.
    pub(crate) fn set_priority(&mut self, id: ThreadId, priority: Priority) {
        self.choices_changed();
        let slot = &mut self.slots[id.index()];
        slot.params.priority = priority;
        let params = slot.params;
        match slot.state {
            State::Ready => self.sched.update(id, params),
            State::Blocked => {
                if let Some(WaitOn(list)) = slot.wait_on {
                    // SAFETY: as in `expire_thread`.
                    let list = unsafe { &mut *list.cast_mut() };
                    list.0.remove(&mut self.wait_links, id);
                    let slots = &self.slots;
                    list.0.insert_ordered(&mut self.wait_links, id, |other| {
                        slots[other.index()].params.priority > priority
                    });
                }
            }
            State::Free | State::Exited | State::Suspended => {}
        }
    }

    /// Stops a thread being run, now if it could be running, or else when it next could be. One on
    /// another CPU is told by the interrupt that goes as the kernel lock does.
    fn suspend(&mut self, id: ThreadId) {
        let slot = &mut self.slots[id.index()];
        match slot.state {
            State::Ready => {
                slot.suspended = true;
                slot.state = State::Suspended;
                self.sched.remove(id);
                if self.current_or_none() == Some(id) {
                    self.cpu().yielding = true;
                }
                self.forget_metairq(id);
                self.choices_changed();
            }
            State::Blocked => slot.suspended = true,
            State::Free | State::Exited | State::Suspended => {}
        }
    }

    fn resume(&mut self, id: ThreadId) {
        let slot = &mut self.slots[id.index()];
        slot.suspended = false;
        if slot.state == State::Suspended {
            self.make_ready(id);
        }
    }

    /// Ends a sleep early. Waiting for something in particular isn't a sleep, and goes on.
    fn wake_sleeper(&mut self, id: ThreadId) {
        let slot = &self.slots[id.index()];
        if slot.state == State::Blocked && slot.wait_on.is_none() && slot.blocked_on.is_none() {
            self.unblock(id);
        }
    }

    pub(crate) fn base_priority(&self, id: ThreadId) -> Priority {
        self.slots[id.index()].base_priority
    }

    pub(crate) fn held_mutex(&self, id: ThreadId) -> Option<&'static Mutex> {
        self.slots[id.index()].held
    }

    pub(crate) fn set_held_mutex(&mut self, id: ThreadId, mutex: Option<&'static Mutex>) {
        self.slots[id.index()].held = mutex;
    }

    pub(crate) fn blocked_on(&self, id: ThreadId) -> Option<&'static Mutex> {
        self.slots[id.index()].blocked_on
    }

    pub(crate) fn set_blocked_on(&mut self, id: ThreadId, mutex: &'static Mutex) {
        self.slots[id.index()].blocked_on = Some(mutex);
    }

    pub(crate) fn priority_of(&self, id: ThreadId) -> Priority {
        self.slots[id.index()].params.priority
    }

    /// Takes a waiter off its list and stops its clock, leaving it blocked, for whoever is about to
    /// deal with what it wants with the lock let go. [`Kernel::release_held`] ends that, and nothing
    /// else can, so it has to happen.
    pub(crate) fn hold_waiter(&mut self, list: &mut WaitList, id: ThreadId) {
        list.0.remove(&mut self.wait_links, id);
        self.timeouts.cancel(Self::timeout_id(id));
        self.slots[id.index()].wait_on = None;
    }

    /// Readies a thread held by [`Kernel::hold_waiter`] or [`block_held`].
    pub(crate) fn release_held(&mut self, id: ThreadId) {
        self.unblock(id);
    }
}

/// A list of threads blocked on something, most urgent first.
pub struct WaitList(IdList);

impl WaitList {
    pub const fn new() -> Self {
        Self(IdList::new())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Default for WaitList {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(CONFIG_USERSPACE)]
impl Kernel {
    /// Takes the most urgent waiter off a list while leaving it blocked, for whoever is now
    /// dealing with what it wants, who will call [`Kernel::finish_waiter`].
    pub(crate) fn take_waiter(&mut self, list: &mut WaitList) -> Option<ThreadId> {
        let id = list.0.pop_front(&mut self.wait_links)?;
        self.slots[id.index()].wait_on = None;
        Some(id)
    }

    /// Readies a thread [`Kernel::take_waiter`] returned.
    pub(crate) fn finish_waiter(&mut self, id: ThreadId) {
        if self.slots[id.index()].state == State::Blocked {
            self.unblock(id);
        }
    }
}

/// Blocks the current thread on `list` and reports how the wait ended.
pub(crate) fn wait(guard: KernelGuard, list: &KCell<WaitList>, timeout: Timeout) -> Result<(), WaitError> {
    wait_with(guard, list, timeout, WaitData::NONE).map(|_| ())
}

/// As [`wait`], leaving `data` for whoever ends the wait, and returning what they left in its place.
pub(crate) fn wait_with(
    guard: KernelGuard,
    list: &KCell<WaitList>,
    timeout: Timeout,
    data: WaitData,
) -> Result<WaitData, WaitError> {
    wait_then(guard, list, timeout, data, |_| {})
}

/// As [`wait_with`], running `then` once the thread is on the list, with the lock still held and
/// before giving up the CPU.
pub(crate) fn wait_then(
    mut guard: KernelGuard,
    list: &KCell<WaitList>,
    timeout: Timeout,
    data: WaitData,
    then: impl FnOnce(&mut KernelGuard),
) -> Result<WaitData, WaitError> {
    if timeout == Timeout::NoWait {
        return Err(WaitError::WouldBlock);
    }
    assert!(!crate::irq::in_isr(), "blocking call in an interrupt handler");
    let list = list.get(&mut guard.token) as *mut WaitList;
    let k = kernel(&mut guard);
    // SAFETY: `list` came from a live KCell, and the lock is still held.
    k.block_current(Some(unsafe { &mut *list }), timeout);
    let id = k.current();
    k.slots[id.index()].wait_data = data;
    then(&mut guard);
    Cpu::reschedule();
    let slot = &kernel(&mut guard).slots[id.index()];
    if slot.timed_out {
        Err(WaitError::TimedOut)
    } else {
        Ok(slot.wait_data)
    }
}

/// Blocks the current thread until someone calls [`Kernel::release_held`], which it's already
/// arranged for. The caller keeps the lock, as it comes back with it held.
pub(crate) fn block_held(guard: &mut KernelGuard) {
    kernel(guard).block_current(None, Timeout::Forever);
    Cpu::reschedule();
}

/// Blocks the current thread on no list at all, for `timeout`, or until [`Kernel::wake_poller`]. The
/// caller keeps the lock, as it comes back with it held.
#[cfg(CONFIG_POLL)]
pub(crate) fn block_polling(guard: &mut KernelGuard, timeout: Timeout) {
    kernel(guard).block_current(None, timeout);
    Cpu::reschedule();
}

/// A thread taking the kernel lock that another CPU has ended meanwhile goes no further: it switches
/// away, for good. It was spinning for the lock with interrupts masked, so the interrupt telling it comes
/// after, and whatever it was about to do to itself, a yield, a wait, a priority, is for a thread that's
/// off every queue now. Only from a thread, at the outermost hold: any deeper, and it already held the
/// lock when it was ended, which can't be. Not while it holds a spinlock, which would never be let go:
/// it goes on, what it does to itself is undone (see [`Kernel::current_ended`]), and the interrupt
/// switches it away once the last spinlock goes and unmasks it.
///
/// It's also how a thread that ended itself with no hold of the lock leaves, as a user fault does: the switch it asks for
/// takes the lock, comes here, and is asked for again with it held, as `hermes_pick_switch` has to find it.
#[cfg(CONFIG_SMP)]
pub(crate) fn leave_if_ended(guard: &mut KernelGuard) {
    if crate::irq::in_isr() || crate::sync::spinlocks_held_here() > 0 {
        return;
    }
    let k = kernel(guard);
    let Some(id) = k.current_or_none() else {
        return;
    };
    if k.slots[id.index()].state == State::Exited {
        Cpu::reschedule();
        unreachable!("an ended thread was rescheduled");
    }
}

/// Where the port's `reschedule` gets its orders.
#[unsafe(no_mangle)]
extern "C" fn hermes_pick_switch(out: *mut [*mut Context; 2]) -> bool {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    #[cfg(not(CONFIG_SMP))]
    let next = {
        let best = k.sched.peek();
        let best = k.recover_metairq(best);
        match k.current_or_none() {
            None => best,
            Some(id) => {
                let slot = &k.slots[id.index()];
                let per_cpu = &k.cpus[Cpu::cpu_id()];
                let current = preempt::Current {
                    id,
                    runnable: slot.state == State::Ready,
                    may_be_preempted: per_cpu.yielding
                        || (slot.params.priority >= NUM_COOP_PRIORITIES as Priority && per_cpu.sched_lock == 0),
                };
                let best_is_metairq = best.is_some_and(|best| is_metairq(k.slots[best.index()].params));
                next_thread_metairq(
                    current,
                    best,
                    best_is_metairq,
                    ActiveScheduler::PREEMPTIVE || per_cpu.yielding,
                )
            }
        }
    };
    // An ended thread holding a spinlock keeps the CPU until it lets go, as the lock would otherwise be
    // held for good: the interrupt that's waiting switches it away then.
    #[cfg(CONFIG_SMP)]
    if k.current_ended() && crate::sync::spinlocks_held_here() > 0 {
        return false;
    }
    #[cfg(CONFIG_SMP)]
    let next = k.choose(Cpu::cpu_id());
    k.cpu().yielding = false;
    let Some(next) = next else {
        return false;
    };
    let current = k.current_or_none();
    #[cfg(CONFIG_STACK_SENTINEL)]
    if let Some(id) = current {
        check_stack(&k.slots[id.index()], id);
    }
    let from = current.map_or(BOOT_CONTEXT + Cpu::cpu_id(), |id| id.index());
    #[cfg(CONFIG_TELEMETRY)]
    crate::telemetry::on_switch(current, next);
    #[cfg(all(CONFIG_TRACING, not(CONFIG_TRACING_CTF)))]
    crate::tracing::on_switch(current, next);
    #[cfg(CONFIG_TRACING_CTF)]
    {
        // Zephyr's events carry the thread's name, which is in the slot this already has.
        #[cfg(CONFIG_THREAD_NAME)]
        let name = |id: ThreadId| k.slots[id.index()].name.as_str().as_bytes();
        #[cfg(not(CONFIG_THREAD_NAME))]
        let name = |_: ThreadId| -> &[u8] { b"" };
        crate::tracing::on_switch(current.map(|id| (id, name(id))), (next, name(next)));
    }
    // The kernel lock stays held across the switch, which is what stops another CPU picking up the
    // thread that's leaving while this one is still on its stack. It's that thread's to let go of,
    // as deep as it left it, and the one coming in gets back how deep it was. This call's own guard
    // is one more, which goes on the way out. See §7.25.
    #[cfg(CONFIG_SMP)]
    {
        let depth = crate::lock::depth_on_this_cpu();
        assert!(depth > 1, "a switch without the kernel lock held");
        if let Some(id) = current {
            k.slots[id.index()].lock_depth = depth - 1;
        }
        crate::lock::set_depth_on_this_cpu(k.slots[next.index()].lock_depth + 1);
        // What's leaving could run on another CPU now, once that can take the lock.
        k.choices_changed();
        #[cfg(CONFIG_TIMESLICING_POLICY)]
        let ticks = k.slice_of(next);
        #[cfg(not(CONFIG_TIMESLICING_POLICY))]
        let ticks = k.sched.slice_ticks();
        k.cpu().slice_ticks = ticks;
        k.cpu().slice.restart(ticks);
    }
    k.note_switch(current, next);
    #[cfg(CONFIG_THREAD_RUNTIME_STATS)]
    k.count_usage(current, next);
    #[cfg(CONFIG_TIMESLICING_POLICY)]
    k.choose_slice(next);
    // The scheduler lock is the thread's: what leaves takes its count with it, and what comes gets its own.
    if let Some(id) = current {
        k.slots[id.index()].sched_lock = k.cpu().sched_lock;
    }
    k.cpu().sched_lock = k.slots[next.index()].sched_lock;
    k.cpu().current = Some(next);
    k.sched.on_switch(next);
    // The time since the last alarm was someone else's, and a fresh slice mustn't pay for it.
    k.cpu().last_tick = SysTimer::now();
    // Leaving an idle thread, there may be a slice to time where there was none.
    if current.is_none_or(|id| id.index() < CPUS) && next.index() >= CPUS {
        k.program_alarm();
    }
    Cpu::set_stack_limit(stack_limit(&k.slots[next.index()]));
    #[cfg(CONFIG_ARCH_STACKWALK)]
    {
        let slot = &k.slots[next.index()];
        let bottom = slot.stack_bottom;
        #[cfg(any(CONFIG_MPU_STACK_GUARD, CONFIG_PMP_STACK_GUARD))]
        let usable = match stack_guard(slot) {
            0 => bottom + size_of::<usize>(),
            guard => guard + guard_size(),
        };
        #[cfg(not(any(CONFIG_MPU_STACK_GUARD, CONFIG_PMP_STACK_GUARD)))]
        let usable = bottom + size_of::<usize>();
        let top = if bottom == 0 { 0 } else { bottom + slot.stack_size };
        crate::stackwalk::note_stack(Cpu::cpu_id(), bottom, usable.min(top), top);
    }
    #[cfg(any(CONFIG_MPU_STACK_GUARD, CONFIG_PMP_STACK_GUARD))]
    {
        use hermes_drivers::memprot::{MemProtect, Protection};
        Protection::set_stack_guard(stack_guard(&k.slots[next.index()]));
    }
    #[cfg(CONFIG_USERSPACE)]
    if let Some(user) = k.slots[next.index()].user {
        Cpu::set_kernel_stack(k.slots[next.index()].kernel_sp);
        crate::domain::activate(&mut guard.token, user.domain);
    }
    // SAFETY: the port passes a valid out-pointer.
    unsafe { *out = [context_of(from), context_of(next.index())] };
    true
}

/// The lowest address a thread's stack can use, which leaves the canary alone. A user thread has
/// two stacks, so no one limit, and the memory protection hardware looks after the one it can reach.
fn stack_limit(slot: &Slot) -> usize {
    #[cfg(CONFIG_USERSPACE)]
    if slot.user.is_some() {
        return 0;
    }
    if slot.stack_bottom == 0 {
        return 0;
    }
    slot.stack_bottom + size_of::<usize>()
}

/// Where the memory protection's stack guard goes in a thread's stack: the first place above the
/// canary it can be aligned to. Or 0 for none, for a user thread, as for `stack_limit`, or for a
/// stack too small to have one and still be of use.
#[cfg(any(CONFIG_MPU_STACK_GUARD, CONFIG_PMP_STACK_GUARD))]
fn stack_guard(slot: &Slot) -> usize {
    #[cfg(CONFIG_USERSPACE)]
    if slot.user.is_some() {
        return 0;
    }
    if slot.stack_bottom == 0 {
        return 0;
    }
    let start = guard_start(slot.stack_bottom);
    if start + 2 * guard_size() > slot.stack_bottom + slot.stack_size {
        return 0;
    }
    start
}

#[cfg(any(CONFIG_MPU_STACK_GUARD, CONFIG_PMP_STACK_GUARD))]
fn guard_size() -> usize {
    use hermes_drivers::memprot::{MemProtect, Protection};
    Protection::STACK_GUARD_SIZE
}

#[cfg(any(CONFIG_MPU_STACK_GUARD, CONFIG_PMP_STACK_GUARD))]
fn guard_start(stack_bottom: usize) -> usize {
    (stack_bottom + size_of::<usize>()).next_multiple_of(guard_size())
}

/// How much of the bottom of a stack starting at `stack_bottom` is never the thread's to use: the
/// canary, and the stack guard, with what aligning it leaves between them.
#[cfg(all(CONFIG_INIT_STACKS, any(CONFIG_MPU_STACK_GUARD, CONFIG_PMP_STACK_GUARD)))]
pub(crate) fn reserved_bottom(stack_bottom: usize) -> usize {
    guard_start(stack_bottom) + guard_size() - stack_bottom
}

/// How much of the bottom of a stack is never the thread's to use: the canary, if there's one.
#[cfg(all(CONFIG_INIT_STACKS, not(any(CONFIG_MPU_STACK_GUARD, CONFIG_PMP_STACK_GUARD))))]
pub(crate) fn reserved_bottom(_stack_bottom: usize) -> usize {
    if cfg!(CONFIG_STACK_SENTINEL) {
        size_of::<usize>()
    } else {
        0
    }
}

#[cfg(CONFIG_STACK_SENTINEL)]
fn check_stack(slot: &Slot, id: ThreadId) {
    if slot.stack_bottom != 0 {
        // SAFETY: `stack_bottom` is the low end of this thread's static stack.
        let canary = unsafe { (slot.stack_bottom as *const usize).read_volatile() };
        assert!(canary == STACK_CANARY, "stack overflow in thread {}", id.0);
    }
}

pub(crate) fn irq_exit_reschedule() {
    let _guard = KernelGuard::lock();
    Cpu::reschedule();
}

/// Switches away if the scheduler now prefers another thread. From an interrupt
/// handler this waits until the handler unwinds.
pub(crate) fn reschedule_unless_isr() {
    if !crate::irq::in_isr() {
        Cpu::reschedule();
    }
}

/// Where every thread starts, with interrupts already enabled.
#[unsafe(no_mangle)]
extern "C" fn hermes_thread_main(arg: usize) -> ! {
    // What switched here left the kernel lock held for this, which has no guard to let it go.
    #[cfg(CONFIG_SMP)]
    crate::lock::finish_first_switch();
    let id = ThreadId(arg as u16);
    let slot = {
        let mut guard = KernelGuard::lock();
        kernel(&mut guard).slots[id.index()]
    };
    #[cfg(CONFIG_USERSPACE)]
    if let Some(user) = slot.user {
        // SAFETY: the switch to this thread activated its domain.
        unsafe { Cpu::enter_user(user.pc, user.arg, user.sp, slot.kernel_sp) };
    }
    slot.entry.expect("thread has no entry point")();
    exit_with_code(0);
}

/// Ends the current thread, with `code` as what it leaves behind.
pub(crate) fn exit_with_code(code: usize) -> ! {
    // Held into the switch, as `hermes_pick_switch` has to find it with several CPUs: or see `leave_if_ended`. On
    // Cortex-M `reschedule` lets interrupts in before the switch even so. They, and other CPUs, find a thread that's ended
    // and not gone, and start nothing on its stack: `Kernel::still_leaving`.
    let _guard = KernelGuard::lock();
    end_current(ThreadEnd::Exited(code));
    Cpu::reschedule();
    unreachable!("exited thread was rescheduled");
}

/// Ends the current thread from wherever it is in its calls, as returning from its entry would, with
/// `code` as what [`Thread::end`] and a dynamic thread's `join` say it left. Nothing on its stack is
/// dropped: that's the caller's to see to, as it is for C's `pthread_exit`, which this is for.
pub fn exit(code: usize) -> ! {
    assert!(!crate::irq::in_isr(), "ending a thread from an interrupt handler");
    crate::sync::assert_no_spinlock_held();
    exit_with_code(code)
}

/// Marks the current thread finished. It keeps running until the next reschedule, which the
/// caller has to do, with no more use of this thread's user state.
pub(crate) fn end_current(end: ThreadEnd) {
    let mut guard = KernelGuard::lock();
    let id = kernel(&mut guard).current();
    // With several CPUs, another can have killed it while it was on its way here: it's ended already, and
    // ending it twice would count its domain's threads down twice. All that's left is to switch away.
    if kernel(&mut guard).slots[id.index()].state == State::Exited {
        return;
    }
    finish(&mut guard, id, end);
}

fn finish(guard: &mut KernelGuard, id: ThreadId, end: ThreadEnd) {
    let k = kernel(guard);
    let slot = &mut k.slots[id.index()];
    let was_ready = slot.state == State::Ready;
    slot.state = State::Exited;
    slot.end = Some(end);
    if was_ready {
        k.sched.remove(id);
    }
    k.forget_metairq(id);
    k.choices_changed();
    k.timeouts.cancel(Kernel::timeout_id(id));
    #[cfg(CONFIG_POLL)]
    crate::poll::thread_ended(guard, id);
    #[cfg(CONFIG_USERSPACE)]
    if let Some(user) = kernel(guard).slots[id.index()].user {
        crate::domain::thread_ended(&mut guard.token, user.domain, user.own_stack);
        crate::ipc::thread_ended(guard, id);
    }
}

/// Ends another thread, wherever it is. Any kernel call it was making just stops, so this is only
/// for threads that are in user mode or blocked waiting for something that will never need them
/// again, or for a work queue's thread that's run too long, from the timer's interrupt, which can have
/// come in on that thread: it never runs again once the interrupt ends. Mutexes it had are let go.
#[cfg(any(CONFIG_USERSPACE, CONFIG_SMP, CONFIG_WORKQUEUE_WORK_TIMEOUT))]
pub(crate) fn kill(id: ThreadId) {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    assert!(
        k.current_or_none() != Some(id) || crate::irq::in_isr(),
        "a thread can't kill itself"
    );
    // With a page on the way, it can't be left there: nothing else could finish that.
    #[cfg(CONFIG_DEMAND_PAGING)]
    while kernel(&mut guard).slots[id.index()].unstoppable > 0 {
        guard = crate::mm::paging::wait_for_progress(guard);
    }
    let k = kernel(&mut guard);
    let slot = &mut k.slots[id.index()];
    let mutex = slot.blocked_on.take();
    match slot.state {
        State::Free | State::Exited => return,
        State::Blocked => {
            if let Some(WaitOn(list)) = slot.wait_on.take() {
                // SAFETY: as in `expire_thread`.
                let list = unsafe { &mut *list.cast_mut() };
                list.0.remove(&mut k.wait_links, id);
            }
        }
        State::Ready | State::Suspended => {}
    }
    finish(&mut guard, id, ThreadEnd::Killed);
    if let Some(mutex) = mutex {
        crate::sync::mutex_waiter_left(&mut guard, mutex);
    }
    #[cfg(CONFIG_USERSPACE)]
    crate::sync::futex_thread_killed(&mut guard, id);
    // A system call can be stopped part way through. Today only a zbus publish holds a mutex across
    // anything that can be interrupted, and what it was protecting is a message any bytes will do for.
    Mutex::release_all_held(&mut guard, id);
}

/// How the thread finished, if it has.
#[cfg(any(CONFIG_USERSPACE, CONFIG_DYNAMIC_THREAD))]
#[cfg_attr(not(any(CONFIG_LOADER, CONFIG_DYNAMIC_THREAD)), allow(dead_code))]
pub(crate) fn end_of(id: ThreadId) -> Option<ThreadEnd> {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    if k.has_left(id) { k.slots[id.index()].end } else { None }
}

/// Waits until the thread isn't an ended one that's still on a CPU, letting go of the kernel lock meanwhile, for what
/// gives its stack or its slot to another. An interrupt can't: the thread it came in on leaves once it's over, and
/// the CPU that another is on can be in an interrupt that waits for the thread here.
fn wait_until_left(mut guard: KernelGuard, id: ThreadId) -> KernelGuard {
    while kernel(&mut guard).still_leaving(id) {
        assert!(
            !crate::irq::in_isr(),
            "an ended thread is still on a CPU: an interrupt handler has to come back once `is_finished` says it's left"
        );
        crate::sync::assert_no_spinlock_held();
        drop(guard);
        core::hint::spin_loop();
        guard = KernelGuard::lock();
    }
    guard
}

/// Gives a finished thread's slot back, after which its stacks can go as well. Killed, it can still be on another
/// CPU, in a system call, until that CPU takes the interrupt `kill` sent, and this waits for that: see §7.60.
#[cfg(any(CONFIG_USERSPACE, CONFIG_DYNAMIC_THREAD))]
#[cfg_attr(not(any(CONFIG_LOADER, CONFIG_DYNAMIC_THREAD)), allow(dead_code))]
pub(crate) fn reap(id: ThreadId) {
    let mut guard = wait_until_left(KernelGuard::lock(), id);
    let k = kernel(&mut guard);
    assert!(k.current_or_none() != Some(id), "a thread can't free its own stack");
    let slot = &mut k.slots[id.index()];
    assert!(slot.state == State::Exited, "reaping a live thread");
    *slot = Slot::new();
}

/// The thread running now, if the scheduler has started. Says nothing about an interrupt handler
/// that's running on top of it.
#[cfg(CONFIG_LOG)]
pub(crate) fn current_or_none(guard: &mut KernelGuard) -> Option<ThreadId> {
    kernel(guard).current_or_none()
}

/// Whether threads have started running.
#[cfg(CONFIG_DEMAND_PAGING)]
pub(crate) fn scheduler_running(guard: &mut KernelGuard) -> bool {
    kernel(guard).current_or_none().is_some()
}

/// The current thread has started moving a page, and has to finish.
#[cfg(CONFIG_DEMAND_PAGING)]
pub(crate) fn paging_started(guard: &mut KernelGuard) {
    let k = kernel(guard);
    let current = k.current().index();
    let slot = &mut k.slots[current];
    assert!(!slot.paging, "paging on behalf of what's paging");
    slot.paging = true;
    slot.unstoppable += 1;
}

/// The current thread has finished moving a page. Someone may want to kill it.
#[cfg(CONFIG_DEMAND_PAGING)]
pub(crate) fn paging_finished(guard: &mut KernelGuard) {
    let k = kernel(guard);
    let current = k.current().index();
    let slot = &mut k.slots[current];
    slot.paging = false;
    slot.unstoppable -= 1;
}

/// Whether the current thread is moving a page.
#[cfg(CONFIG_DEMAND_PAGING)]
pub(crate) fn in_paging(guard: &mut KernelGuard) -> bool {
    let k = kernel(guard);
    k.slots[k.current().index()].paging
}

/// The current thread can't be stopped for a moment: see `mm::paging::UserPin`.
#[cfg(all(CONFIG_DEMAND_PAGING, CONFIG_USERSPACE))]
pub(crate) fn hold_unstoppable(guard: &mut KernelGuard) {
    let k = kernel(guard);
    let current = k.current().index();
    k.slots[current].unstoppable += 1;
}

#[cfg(all(CONFIG_DEMAND_PAGING, CONFIG_USERSPACE))]
pub(crate) fn release_unstoppable(guard: &mut KernelGuard) {
    let k = kernel(guard);
    let current = k.current().index();
    k.slots[current].unstoppable -= 1;
    if k.slots[current].unstoppable == 0 {
        crate::mm::paging::wake_waiters(guard);
    }
}

/// The domain the current thread runs in, if it's a user thread.
#[cfg(CONFIG_USERSPACE)]
pub(crate) fn current_domain(guard: &mut KernelGuard) -> Option<crate::domain::DomainId> {
    let k = kernel(guard);
    let id = k.current();
    k.slots[id.index()].user.map(|u| u.domain)
}

/// Stack storage for one thread. Declare it in a static.
#[repr(align(16))]
pub struct Stack<const N: usize>(UnsafeCell<MaybeUninit<[u8; N]>>);

// SAFETY: only the thread using the stack touches it, apart from the canary check.
unsafe impl<const N: usize> Sync for Stack<N> {}

impl<const N: usize> Stack<N> {
    pub const fn new() -> Self {
        Self(UnsafeCell::new(MaybeUninit::uninit()))
    }

    pub fn region(&'static self) -> (*mut u8, usize) {
        (self.0.get().cast(), N)
    }
}

impl<const N: usize> Default for Stack<N> {
    fn default() -> Self {
        Self::new()
    }
}

const NO_THREAD: u16 = u16::MAX;

/// The first CPU's idle thread's slot, as it's the first to start.
#[cfg(CONFIG_CPU_LOAD)]
pub(crate) const IDLE_THREAD: ThreadId = ThreadId(0);

/// True if it's the idle thread running, or which an interrupt handler has interrupted.
#[cfg(CONFIG_CPU_LOAD)]
pub(crate) fn idle_is_current(guard: &mut KernelGuard) -> bool {
    let current = kernel(guard).current_or_none();
    // One idle thread per CPU, the first slots of all.
    current.is_some_and(|id| id.index() < CPUS)
}

/// A thread declared in a static with `thread!`.
pub struct Thread {
    entry: fn(),
    stack: fn() -> (*mut u8, usize),
    priority: Priority,
    id: AtomicU16,
    #[cfg(CONFIG_USERSPACE)]
    user: Option<UserSpec>,
    /// Which CPUs it may run on, kept from one start to the next.
    #[cfg(CONFIG_SCHED_CPU_MASK)]
    cpu_mask: core::sync::atomic::AtomicU16,
    #[cfg(CONFIG_THREAD_NAME)]
    name: &'static str,
}

/// What makes a statically declared thread a user thread.
#[cfg(CONFIG_USERSPACE)]
struct UserSpec {
    stack: fn() -> (*mut u8, usize),
    domain: &'static crate::domain::MemDomain,
}

impl Thread {
    pub const fn new(entry: fn(), stack: fn() -> (*mut u8, usize), priority: Priority) -> Self {
        Self {
            entry,
            stack,
            priority,
            id: AtomicU16::new(NO_THREAD),
            #[cfg(CONFIG_USERSPACE)]
            user: None,
            #[cfg(CONFIG_SCHED_CPU_MASK)]
            cpu_mask: core::sync::atomic::AtomicU16::new(hermes_kcore::smp::ALL_CPUS),
            #[cfg(CONFIG_THREAD_NAME)]
            name: "",
        }
    }

    /// What it's called once it's started, with `CONFIG_THREAD_NAME`. Without that, it's dropped here.
    #[allow(unused_mut, unused_variables)]
    pub const fn named(mut self, name: &'static str) -> Self {
        #[cfg(CONFIG_THREAD_NAME)]
        {
            self.name = name;
        }
        self
    }

    /// A thread that runs `entry` in user mode, in `domain`. `kernel_stack` is for its
    /// system calls and interrupts, and `user_stack` the one it runs on, whole pages.
    #[cfg(CONFIG_USERSPACE)]
    pub const fn new_user(
        entry: fn(),
        kernel_stack: fn() -> (*mut u8, usize),
        user_stack: fn() -> (*mut u8, usize),
        domain: &'static crate::domain::MemDomain,
        priority: Priority,
    ) -> Self {
        Self {
            entry,
            stack: kernel_stack,
            priority,
            id: AtomicU16::new(NO_THREAD),
            user: Some(UserSpec {
                stack: user_stack,
                domain,
            }),
            #[cfg(CONFIG_SCHED_CPU_MASK)]
            cpu_mask: core::sync::atomic::AtomicU16::new(hermes_kcore::smp::ALL_CPUS),
            #[cfg(CONFIG_THREAD_NAME)]
            name: "",
        }
    }

    /// Its current slot, if it's been started.
    pub fn id(&'static self) -> Option<ThreadId> {
        match self.id.load(Ordering::Relaxed) {
            NO_THREAD => None,
            id => Some(ThreadId(id)),
        }
    }

    /// Changes its priority from now on, keeping whatever it inherits from mutexes it holds. It lasts until
    /// the thread is next started, which puts back the one it was declared with.
    pub fn set_priority(&'static self, priority: Priority) {
        if let Some(id) = self.id() {
            set_priority_of(id, priority);
        }
    }

    /// Stops it being run until [`Thread::resume`]. A thread in the middle of a wait finishes the wait
    /// first, by timeout or otherwise, and stops when it could run. It stays in possession of whatever
    /// it holds, so if that's a mutex, others can be left waiting for it. Other than from an interrupt,
    /// it doesn't return until the thread is off whichever CPU it was on.
    pub fn suspend(&'static self) {
        let Some(id) = self.id() else {
            return;
        };
        {
            let mut guard = KernelGuard::lock();
            kernel(&mut guard).suspend(id);
            reschedule_unless_isr();
        }
        #[cfg(CONFIG_SMP)]
        if !crate::irq::in_isr() {
            loop {
                let mut guard = KernelGuard::lock();
                let k = kernel(&mut guard);
                // Somebody may have resumed it in the meantime, and then it's staying.
                if !k.on_other_cpu(id) || k.slots[id.index()].state == State::Ready {
                    return;
                }
                drop(guard);
                core::hint::spin_loop();
            }
        }
    }

    /// Lets a suspended thread run again.
    pub fn resume(&'static self) {
        if let Some(id) = self.id() {
            let mut guard = KernelGuard::lock();
            kernel(&mut guard).resume(id);
            reschedule_unless_isr();
        }
    }

    /// Ends a sleep early. Does nothing if it isn't asleep: a thread waiting for something in particular
    /// goes on waiting.
    pub fn wakeup(&'static self) {
        if let Some(id) = self.id() {
            let mut guard = KernelGuard::lock();
            kernel(&mut guard).wake_sleeper(id);
            reschedule_unless_isr();
        }
    }

    /// How the thread finished, once it has, and has left its stack: so not in the interrupt that ended it, if that came
    /// in on it.
    pub fn end(&'static self) -> Option<ThreadEnd> {
        let id = self.id.load(Ordering::Relaxed);
        if id == NO_THREAD {
            return None;
        }
        let mut guard = KernelGuard::lock();
        let k = kernel(&mut guard);
        if k.has_left(ThreadId(id)) {
            k.slots[id as usize].end
        } else {
            None
        }
    }

    /// Ends a user thread, wherever it's got to, as if it had faulted. Nothing can be done for what
    /// it had already been given: a message or a semaphore's unit handed to it just before this,
    /// which it hadn't got back to user mode with, is lost. It can be the thread an interrupt handler came in on,
    /// which never goes back to user mode, and has finished once the handler has. So the same handler can't start it
    /// again: see [`Thread::start`].
    #[cfg(CONFIG_USERSPACE)]
    pub fn kill(&'static self) {
        assert!(
            self.user.is_some(),
            "only user threads can be killed: others may hold a mutex"
        );
        let id = self.id.load(Ordering::Relaxed);
        if id != NO_THREAD {
            let guard = KernelGuard::lock();
            kill(ThreadId(id));
            reschedule_unless_isr();
            drop(guard);
        }
    }

    /// Makes the thread runnable. A thread that has exited can be started again, and from an interrupt handler once
    /// [`Thread::is_finished`] says it has: ended, it can still be on its stack, on another CPU or under the handler
    /// itself. A thread waits here until it isn't. A handler can't, and panics.
    pub fn start(&'static self) {
        self.start_with_deadline(None);
    }

    /// As [`Thread::start`], with a deadline for earliest-deadline-first scheduling.
    pub fn start_with_deadline(&'static self, deadline: Option<Instant>) {
        let (stack, size) = (self.stack)();
        #[cfg(CONFIG_USERSPACE)]
        let user = self.user.as_ref().map(|spec| {
            let (user_stack, user_size) = (spec.stack)();
            let domain = spec.domain.id();
            let region = crate::domain::Region::new(user_stack as usize, user_size, crate::domain::Access::ReadWrite);
            crate::domain::add_region(domain, region).expect("can't give a user thread its stack");
            UserEntry {
                pc: crate::thread::user_trampoline as *const () as usize,
                arg: self.entry as *const () as usize,
                sp: (user_stack as usize + user_size) & !15,
                domain,
                own_stack: Some(region),
            }
        });
        let mut guard = KernelGuard::lock();
        let existing = self.id.load(Ordering::Relaxed);
        if existing != NO_THREAD {
            guard = wait_until_left(guard, ThreadId(existing));
            let slot = &mut kernel(&mut guard).slots[existing as usize];
            assert!(slot.state == State::Exited, "thread is already running");
            slot.state = State::Free;
        }
        let k = kernel(&mut guard);
        assert!(self.priority < IDLE_PRIORITY || self.is_idle(), "priority out of range");
        let id = spawn(k, self.entry, stack, size, self.priority, deadline);
        #[cfg(CONFIG_SCHED_CPU_MASK)]
        {
            k.slots[id.index()].cpu_mask = self.cpu_mask.load(Ordering::Relaxed);
        }
        self.id.store(id.0, Ordering::Relaxed);
        #[cfg(CONFIG_THREAD_NAME)]
        introspect::name_slot(k, id, self.name);
        #[cfg(CONFIG_USERSPACE)]
        if let Some(user) = user {
            set_user_entry(&mut guard, id, user);
        }
        reschedule_unless_isr();
    }

    fn is_idle(&self) -> bool {
        self.priority == IDLE_PRIORITY && core::ptr::fn_addr_eq(self.entry, idle_main as fn())
    }

    /// True once the thread has run to completion, or been ended, and left its stack, or if it was never started. It
    /// can be started again then.
    pub fn is_finished(&'static self) -> bool {
        let id = self.id.load(Ordering::Relaxed);
        if id == NO_THREAD {
            return true;
        }
        let mut guard = KernelGuard::lock();
        let k = kernel(&mut guard);
        k.has_left(ThreadId(id))
    }

    /// Says which CPUs it may run on, from now on, as bits: `SCHED_CPU_MASK`. It can be running. If it's
    /// on a CPU that's no longer one of them, it leaves that at the next chance that CPU has. It stays
    /// through a restart. It has to include a CPU that can come up.
    #[cfg(CONFIG_SCHED_CPU_MASK)]
    pub fn set_cpu_mask(&'static self, mask: CpuMask) {
        check_cpu_mask(mask);
        self.cpu_mask.store(mask, Ordering::Relaxed);
        let id = self.id.load(Ordering::Relaxed);
        if id == NO_THREAD {
            return;
        }
        let mut guard = KernelGuard::lock();
        let k = kernel(&mut guard);
        k.slots[id as usize].cpu_mask = mask;
        k.choices_changed();
        reschedule_unless_isr();
    }

    /// Ends a thread, wherever it is, and doesn't return until it's off whichever CPU it was on, so
    /// that nothing of it is still running: its stack is finished with, and it can be started again.
    /// Whatever kernel call it was making just stops. Mutexes it held are let go. One holding a
    /// [`crate::sync::SpinLock`] runs on until it lets go of the last, as an interrupt is how another CPU
    /// is reached: a kernel call it makes meanwhile goes ahead, but what it would do to itself, a wait, a
    /// yield, is undone, and it's never switched away with a spinlock held. This waits until then. Nothing
    /// can be done for what it had already been given, or for what it was protecting with a mutex.
    #[cfg(CONFIG_SMP)]
    pub fn abort(&'static self) {
        assert!(!crate::irq::in_isr(), "aborting from an interrupt handler");
        crate::sync::assert_no_spinlock_held();
        let id = self.id.load(Ordering::Relaxed);
        if id == NO_THREAD {
            return;
        }
        let id = ThreadId(id);
        // The interrupt to its CPU goes as this lock is let go.
        kill(id);
        loop {
            let mut guard = KernelGuard::lock();
            if !kernel(&mut guard).on_other_cpu(id) {
                // A mutex it left behind may have someone for this CPU.
                reschedule_unless_isr();
                return;
            }
            drop(guard);
            core::hint::spin_loop();
        }
    }

    /// Waits for the thread to finish, checking once per millisecond.
    pub fn join(&'static self) {
        while !self.is_finished() {
            sleep(1);
        }
    }
}

fn spawn(
    k: &mut Kernel,
    entry: fn(),
    stack: *mut u8,
    size: usize,
    priority: Priority,
    deadline: Option<Instant>,
) -> ThreadId {
    let id = k.allocate();
    #[cfg(CONFIG_INIT_STACKS)]
    introspect::paint_stack(stack, size);
    #[cfg(CONFIG_STACK_SENTINEL)]
    // SAFETY: the static stack is at least a word long and owned by this thread.
    unsafe {
        stack.cast::<usize>().write_volatile(STACK_CANARY)
    };
    let slot = &mut k.slots[id.index()];
    slot.end = None;
    slot.sched_lock = 0;
    #[cfg(CONFIG_SMP)]
    {
        // It starts out holding the lock it's switched to with. `hermes_thread_main` lets that go.
        slot.lock_depth = 1;
    }
    slot.entry = Some(entry);
    slot.stack_bottom = stack as usize;
    #[cfg(CONFIG_THREAD_STACK_INFO)]
    {
        slot.stack_size = size;
    }
    #[cfg(CONFIG_THREAD_NAME)]
    {
        slot.name = introspect::ThreadName::EMPTY;
    }
    #[cfg(CONFIG_THREAD_RUNTIME_STATS)]
    {
        slot.usage = hermes_kcore::thread_usage::Usage::new();
    }
    #[cfg(CONFIG_USERSPACE)]
    {
        slot.user = None;
        // SAFETY: stays one past the end of the stack, and is only used as an address.
        slot.kernel_sp = unsafe { stack.add(size) } as usize & !15;
    }
    slot.base_priority = priority;
    slot.suspended = false;
    slot.params = ThreadParams { priority, deadline };
    slot.blocked_on = None;
    slot.held = None;
    #[cfg(CONFIG_THREAD_LOCAL_VALUES)]
    {
        k.threads_started = k.threads_started.wrapping_add(1);
        k.slots[id.index()].generation = k.threads_started;
    }
    #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
    k.slices.forget_thread(id);
    // SAFETY: the stack is exclusively this thread's, and it isn't running yet.
    unsafe { *context_of(id.index()) = Cpu::init_context(stack.add(size), id.index()) };
    k.make_ready(id);
    id
}

/// Makes a thread just spawned go to user mode. It hasn't had the chance to run yet: that
/// takes a reschedule, which the caller still has to do.
#[cfg(CONFIG_USERSPACE)]
fn set_user_entry(guard: &mut KernelGuard, id: ThreadId, user: UserEntry) {
    kernel(guard).slots[id.index()].user = Some(user);
    crate::domain::thread_started(&mut guard.token, user.domain);
}

/// How a user thread built into the image gets going, and stopped. Runs in user mode.
#[cfg(CONFIG_USERSPACE)]
extern "C" fn user_trampoline(entry: usize) -> ! {
    // SAFETY: `Thread::start` put a `fn()` here.
    let entry: fn() = unsafe { core::mem::transmute(entry) };
    entry();
    crate::user::exit(0)
}

/// Starts a thread in user mode at `pc`, on a stack in `domain`, and on `kernel_stack`.
#[cfg(CONFIG_USERSPACE)]
#[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
pub(crate) fn spawn_user(user: UserEntry, kernel_stack: (*mut u8, usize), priority: Priority) -> ThreadId {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let id = spawn(k, unreachable_entry, kernel_stack.0, kernel_stack.1, priority, None);
    set_user_entry(&mut guard, id, user);
    reschedule_unless_isr();
    id
}

#[cfg(CONFIG_USERSPACE)]
#[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
fn unreachable_entry() {
    unreachable!("a user thread ran its kernel entry");
}

/// What a thread is doing, as seen from outside.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThreadStatus {
    /// Running, or would be if it had the CPU.
    Ready,
    /// Waiting for something.
    Blocked,
    /// Finished.
    Exited,
    /// Would run, but has been suspended.
    Suspended,
}

/// What's known about a thread, at the moment of asking.
#[derive(Clone, Copy, Debug)]
pub struct ThreadInfo {
    pub status: ThreadStatus,
    pub priority: Priority,
    /// It's the one asking.
    pub is_current: bool,
}

/// Looks at the thread in slot `index`, if there's one there.
pub fn info(index: usize) -> Option<ThreadInfo> {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let slot = k.slots.get(index)?;
    let status = match slot.state {
        State::Free => return None,
        State::Ready => ThreadStatus::Ready,
        State::Blocked => ThreadStatus::Blocked,
        State::Exited => ThreadStatus::Exited,
        State::Suspended => ThreadStatus::Suspended,
    };
    Some(ThreadInfo {
        status,
        priority: slot.params.priority,
        is_current: k.current_or_none() == Some(ThreadId(index as u16)),
    })
}

/// Declares a static thread: `thread!(NAME, stack = 2048, priority = 5, entry);`
#[macro_export]
macro_rules! thread {
    ($name:ident, stack = $stack:expr, priority = $priority:expr, $entry:path) => {
        static $name: $crate::thread::Thread = {
            static STACK: $crate::thread::Stack<{ $stack }> = $crate::thread::Stack::new();
            fn region() -> (*mut u8, usize) {
                STACK.region()
            }
            $crate::thread::Thread::new($entry, region, $priority).named(stringify!($name))
        };
    };
}

/// Declares a static thread that runs in user mode, in a [`crate::domain::MemDomain`]:
/// `user_thread!(NAME, stack = 4096, domain = &DOMAIN, priority = 5, entry);`
#[cfg(CONFIG_USERSPACE)]
#[macro_export]
macro_rules! user_thread {
    ($name:ident, stack = $stack:expr, domain = $domain:expr, priority = $priority:expr, $entry:path) => {
        static $name: $crate::thread::Thread = {
            static KERNEL_STACK: $crate::thread::Stack<{ hermes_config::USER_KERNEL_STACK_SIZE as usize }> =
                $crate::thread::Stack::new();
            static USER_STACK: $crate::domain::UserStack<{ $stack }> = $crate::domain::UserStack::new();
            fn kernel_region() -> (*mut u8, usize) {
                KERNEL_STACK.region()
            }
            fn user_region() -> (*mut u8, usize) {
                USER_STACK.region()
            }
            $crate::thread::Thread::new_user($entry, kernel_region, user_region, $domain, $priority)
        };
    };
}

/// Says which CPUs the current thread may run on. It's on one of them when this returns.
#[cfg(CONFIG_SCHED_CPU_MASK)]
pub fn set_current_cpu_mask(mask: CpuMask) {
    check_cpu_mask(mask);
    assert!(!crate::irq::in_isr(), "in an interrupt handler");
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let id = k.current();
    k.slots[id.index()].cpu_mask = mask;
    k.choices_changed();
    Cpu::reschedule();
}

#[cfg(CONFIG_SCHED_CPU_MASK)]
fn check_cpu_mask(mask: CpuMask) {
    assert!(
        mask & (hermes_kcore::smp::cpu_bit(CPUS) - 1) != 0,
        "a thread with no CPU to run on would never run"
    );
}

/// Gives the CPU to another runnable thread of equal priority, if there is one.
pub fn yield_now() {
    assert!(!crate::irq::in_isr(), "yield in an interrupt handler");
    crate::sync::assert_no_spinlock_held();
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    if k.current_ended() {
        return;
    }
    let id = k.current();
    k.sched.rotate(id);
    k.cpu().yielding = true;
    Cpu::reschedule();
}

/// Blocks for at least `ms` milliseconds.
pub fn sleep(ms: u64) {
    sleep_ticks(crate::time::millis_to_ticks(ms));
}

pub fn sleep_ticks(ticks: u64) {
    assert!(!crate::irq::in_isr(), "sleep in an interrupt handler");
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    k.block_current(None, Timeout::Ticks(ticks));
    Cpu::reschedule();
}

/// Blocks for at least `us` microseconds, and less than a tick more: see [`crate::time::tick_after_us`].
pub fn sleep_us(us: u64) {
    sleep_until(crate::time::tick_after_us(us));
}

/// Blocks until the tick `tick`, or not at all if that's passed. As Zephyr's `k_sleep` with
/// `K_TIMEOUT_ABS_TICKS`: a loop that sleeps until each of a series of ticks keeps to them, however
/// long each time round takes, as long as it's less than the period.
pub fn sleep_until(tick: u64) {
    assert!(!crate::irq::in_isr(), "sleep in an interrupt handler");
    let mut guard = KernelGuard::lock();
    if SysTimer::now() >= tick {
        return;
    }
    kernel(&mut guard).block_current_until(tick);
    Cpu::reschedule();
}

/// Changes a thread's own priority from now on. As [`Thread::set_priority`], for any thread by its id.
pub fn set_priority_of(id: ThreadId, priority: Priority) {
    assert!(priority < IDLE_PRIORITY, "priority out of range");
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    k.slots[id.index()].base_priority = priority;
    crate::sync::mutex_base_priority_changed(&mut guard, id);
    reschedule_unless_isr();
}

/// Changes the current thread's priority from now on.
pub fn set_current_priority(priority: Priority) {
    set_priority_of(current(), priority);
}

/// Stops the current thread until something calls [`Thread::resume`] on it.
pub fn suspend_current() {
    assert!(!crate::irq::in_isr(), "suspending in an interrupt handler");
    crate::sync::assert_no_spinlock_held();
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let id = k.current();
    k.suspend(id);
    Cpu::reschedule();
}

/// The current thread's ID.
pub fn current() -> ThreadId {
    let mut guard = KernelGuard::lock();
    kernel(&mut guard).current()
}

/// The current thread's priority, including any inherited boost.
pub fn current_priority() -> Priority {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let id = k.current();
    k.priority_of(id)
}

/// Sets the current thread's deadline, then lets the scheduler reconsider. Only the
/// earliest-deadline-first scheduler looks at it.
pub fn set_deadline(deadline: Instant) {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let id = k.current();
    let slot = &mut k.slots[id.index()];
    slot.params.deadline = Some(deadline);
    let params = slot.params;
    k.sched.update(id, params);
    k.choices_changed();
    Cpu::reschedule();
}

/// Stops other threads from preempting this one until [`sched_unlock`]. Nests.
pub fn sched_lock() {
    let mut guard = KernelGuard::lock();
    kernel(&mut guard).cpu().sched_lock += 1;
}

pub fn sched_unlock() {
    let mut guard = KernelGuard::lock();
    let cpu = kernel(&mut guard).cpu();
    cpu.sched_lock = cpu.sched_lock.checked_sub(1).expect("sched_unlock without sched_lock");
    if cpu.sched_lock == 0 {
        Cpu::reschedule();
    }
}

static IDLE_STACK: Stack<{ hermes_config::IDLE_STACK_SIZE as usize }> = Stack::new();
static MAIN_STACK: Stack<{ hermes_config::MAIN_STACK_SIZE as usize }> = Stack::new();

/// With several CPUs, this one's choice takes account of idle threads, and nothing's waiting in line
/// behind it. The lock has to go for the wait, but not the masking: an interrupt from another CPU
/// that gets here just after that still ends the wait, and it's its handler that does the rest.
#[cfg(CONFIG_SMP)]
fn idle_main() {
    loop {
        let key = Cpu::irq_lock();
        let moved = {
            let mut guard = KernelGuard::lock();
            let moved = kernel(&mut guard).choose(Cpu::cpu_id()).is_some();
            if moved {
                Cpu::reschedule();
            }
            moved
        };
        if !moved {
            Cpu::idle_wait();
        }
        Cpu::irq_unlock(key);
    }
}

#[cfg(not(CONFIG_SMP))]
fn idle_main() {
    loop {
        let mut guard = KernelGuard::lock();
        let k = kernel(&mut guard);
        let id = k.current();
        // Behind any equal thread; with a cooperative scheduler this is also how
        // woken threads get the CPU.
        k.sched.rotate(id);
        if k.sched.peek() == Some(id) {
            #[cfg(CONFIG_PM)]
            {
                let next_due = k.timeouts.next_deadline();
                crate::pm::system::idle(next_due);
            }
            #[cfg(not(CONFIG_PM))]
            Cpu::idle_wait();
        } else {
            k.cpu().yielding = true;
            Cpu::reschedule();
        }
    }
}

fn main_thread() {
    #[cfg(CONFIG_SMP)]
    crate::smp::start_secondaries();
    #[cfg(CONFIG_WORKQUEUE)]
    crate::workq::init();
    #[cfg(CONFIG_LOG)]
    crate::log::init();
    #[cfg(CONFIG_TELEMETRY)]
    crate::telemetry::init();
    #[cfg(CONFIG_CPU_FREQ)]
    crate::cpu_freq::init();
    crate::device::run_level(InitLevel::PostKernel);
    #[cfg(CONFIG_STATIC_INIT_GNU)]
    crate::static_init::run();
    crate::device::run_level(InitLevel::Application);
    crate::device::boot_finished();
    #[cfg(CONFIG_LOADER_AUTOSTART)]
    crate::loader::start_embedded();
    crate::hermes_app_main();
}

fn on_timer_irq() {
    let mut guard = KernelGuard::lock();
    crate::time::count_timer_interrupt(&mut guard);
    SysTimer::on_interrupt();
    let now = SysTimer::now();
    // No borrow of the kernel is held across a callback, because a delayed work item
    // going on its queue needs to take it again.
    while let Some(timeout) = kernel(&mut guard).timeouts.pop_expired(now) {
        let index = timeout.0 as usize;
        if index < THREADS {
            if let Some(mutex) = kernel(&mut guard).expire_thread(ThreadId(timeout.0)) {
                crate::sync::mutex_waiter_left(&mut guard, mutex);
            }
        } else if index < THREADS + DELAY_SLOTS {
            #[cfg(CONFIG_WORKQUEUE)]
            crate::workq::on_delay_expired(index - THREADS);
        } else {
            crate::sync::timer_expired(&mut guard, index - THREADS - DELAY_SLOTS);
        }
    }
    kernel(&mut guard).finish_tick(now);
    #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
    slice::run_expired(&mut guard);
}

/// Another CPU says something's changed. Coming out of the interrupt is what makes a CPU look at its
/// choice of thread again, so that's all most of them need. The boot CPU may also have a sooner alarm
/// to set for someone, as only it can.
#[cfg(CONFIG_SMP)]
fn on_ipi() {
    if Cpu::cpu_id() == 0 {
        let mut guard = KernelGuard::lock();
        let k = kernel(&mut guard);
        if k.alarm < k.armed {
            k.program_alarm();
        }
    }
}

/// The last the kernel does before letting go of its lock, so all that's left to say about what's just
/// changed goes through here, whichever way it changed: interrupting any CPU that now has a better
/// thread to run. This CPU will find out for itself when it reschedules.
#[cfg(CONFIG_SMP)]
pub(crate) fn before_unlock(token: &mut crate::lock::Token) {
    use hermes_drivers::intc::{Controller, Intc};
    let k = KERNEL.get(token);
    let me = Cpu::cpu_id();
    if k.choices_changed {
        k.choices_changed = false;
        let states = k.cpu_states();
        let kick = cpus_to_kick(
            &k.sched,
            &states,
            me,
            crate::smp::online_mask(),
            |id, cpu| k.allowed_on(id, cpu),
            |id| k.slots[id.index()].params,
            METAIRQ,
        );
        for cpu in 0..CPUS {
            if kick & hermes_kcore::smp::cpu_bit(cpu) != 0 {
                Intc::send_ipi(cpu);
            }
        }
    }
    if me != 0 && k.alarm < k.armed {
        Intc::send_ipi(0);
    }
}

/// Starts the scheduler. Never returns: the boot flow's stack is abandoned.
pub(crate) fn start() -> ! {
    SysTimer::init();
    crate::irq::connect(SysTimer::LINE, 0, on_timer_irq).expect("the timer's line is taken");
    #[cfg(CONFIG_SMP)]
    {
        use hermes_drivers::intc::{Controller, Intc};
        crate::irq::connect(Intc::IPI_LINE, 0, on_ipi).expect("the line between CPUs is taken");
    }
    crate::device::run_level(InitLevel::PreKernel2);

    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let (stack, size) = IDLE_STACK.region();
    let idle = spawn(k, idle_main, stack, size, IDLE_PRIORITY, None);
    #[cfg(CONFIG_THREAD_NAME)]
    introspect::name_slot(k, idle, "idle");
    #[cfg(CONFIG_CPU_LOAD)]
    assert!(idle == IDLE_THREAD);
    let _ = idle;
    // Each CPU's has the slot with its number, so that nothing needs to say which is whose.
    #[cfg(CONFIG_SMP)]
    for cpu in 1..CPUS {
        let (stack, size) = crate::smp::idle_stack(cpu);
        let idle = spawn(k, idle_main, stack, size, IDLE_PRIORITY, None);
        assert!(idle.index() == cpu);
    }
    let (stack, size) = MAIN_STACK.region();
    let _main = spawn(
        k,
        main_thread,
        stack,
        size,
        hermes_config::MAIN_THREAD_PRIORITY as Priority,
        None,
    );
    #[cfg(CONFIG_THREAD_NAME)]
    introspect::name_slot(k, _main, "main");
    k.cpu().last_tick = SysTimer::now();
    k.program_alarm();
    Cpu::reschedule();
    unreachable!("scheduler returned to boot");
}
