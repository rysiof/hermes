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
use hermes_kcore::preempt::{self, next_thread};
#[cfg(any(CONFIG_SCHED_BITMAP, CONFIG_SCHED_EDF, CONFIG_SCHED_FIFO))]
use hermes_kcore::sched;
use hermes_kcore::sched::Scheduler;
use hermes_kcore::timeout::{TimeoutId, TimeoutQueue};
use hermes_kcore::{Instant, Priority, ThreadId, ThreadParams};

#[cfg(CONFIG_DYNAMIC_THREAD)]
pub mod dynamic;
mod introspect;
#[cfg(CONFIG_THREAD_LOCAL_STORAGE)]
pub mod local;
#[cfg(CONFIG_TIMESLICING_POLICY)]
pub mod slice;

#[cfg(any(CONFIG_INIT_STACKS, CONFIG_THREAD_NAME, CONFIG_THREAD_RUNTIME_STATS, CONFIG_THREAD_STACK_INFO))]
pub use introspect::*;

const THREADS: usize = MAX_THREADS as usize;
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

/// How long the CPU can go without a timer interrupt when nothing else is due. Keeps
/// time slicing and periodic bookkeeping alive on one-shot timers.
const MAX_ALARM_TICKS: u64 = hermes_drivers::timer::TICK_HZ / 10;

/// A one-shot timer tick while threads share a level.
#[cfg(CONFIG_SCHED_BITMAP)]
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
    #[cfg(CONFIG_THREAD_NAME)]
    name: introspect::ThreadName,
    #[cfg(CONFIG_THREAD_STACK_INFO)]
    stack_size: usize,
    #[cfg(CONFIG_THREAD_RUNTIME_STATS)]
    usage: hermes_kcore::thread_usage::Usage,
    /// Which of all the threads ever started on this slot this is, for [`local::ThreadLocal`].
    #[cfg(CONFIG_THREAD_LOCAL_STORAGE)]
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
            #[cfg(CONFIG_THREAD_NAME)]
            name: introspect::ThreadName::EMPTY,
            #[cfg(CONFIG_THREAD_STACK_INFO)]
            stack_size: 0,
            #[cfg(CONFIG_THREAD_RUNTIME_STATS)]
            usage: hermes_kcore::thread_usage::Usage::new(),
            #[cfg(CONFIG_THREAD_LOCAL_STORAGE)]
            generation: 0,
        }
    }
}

const STACK_CANARY: usize = 0x5aa5_c33c_u32 as usize;

pub(crate) struct Kernel {
    sched: ActiveScheduler,
    timeouts: TimeoutQueue<TIMEOUT_SLOTS>,
    wait_links: Links<THREADS>,
    slots: [Slot; THREADS],
    current: Option<ThreadId>,
    sched_lock: u32,
    /// The current thread asked to give way, regardless of preemption rules.
    yielding: bool,
    last_tick: u64,
    next_free: u16,
    alarm: u64,
    #[cfg(CONFIG_TIMESLICING_POLICY)]
    slices: slice::Slices,
    #[cfg(CONFIG_THREAD_LOCAL_STORAGE)]
    threads_started: u32,
}

/// Every switch needs raw pointers to both contexts, so they sit outside `Kernel`
/// and are only touched by the port, with interrupts masked.
struct Contexts(UnsafeCell<[Context; THREADS + 1]>);

// SAFETY: only accessed with interrupts masked on the single CPU.
unsafe impl Sync for Contexts {}

static CONTEXTS: Contexts = Contexts(UnsafeCell::new([Context::empty(); THREADS + 1]));

/// Where the boot flow's own context is "saved" on its one and only switch away.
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
    current: None,
    sched_lock: 0,
    yielding: false,
    last_tick: 0,
    next_free: 0,
    alarm: u64::MAX,
    #[cfg(CONFIG_TIMESLICING_POLICY)]
    slices: slice::Slices::new(),
    #[cfg(CONFIG_THREAD_LOCAL_STORAGE)]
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

    pub(crate) fn current(&self) -> ThreadId {
        self.current.expect("no thread is running yet")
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
        slot.state = State::Ready;
        let params = slot.params;
        self.sched.insert(id, params);
    }

    /// Takes the current thread out of the run queue and, if it's waiting on
    /// something, puts it on that wait list with a timeout.
    fn block_current(&mut self, list: Option<&mut WaitList>, timeout: Timeout) {
        crate::sync::assert_no_spinlock_held();
        let id = self.current();
        self.sched.remove(id);
        // It has given up the CPU, even if it's woken before the switch happens, as can
        // occur on ports that defer the switch itself. It goes behind whoever is waiting.
        self.yielding = true;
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

    pub(crate) fn arm_timeout(&mut self, slot: usize, ticks: u64) {
        let deadline = SysTimer::now() + ticks.max(1);
        self.timeouts.arm(TimeoutId((THREADS + slot) as u16), deadline);
        self.program_alarm();
    }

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
        #[cfg(CONFIG_TIMESLICING_POLICY)]
        let slice_alarm_ticks = u64::from(self.sched.running_slice());
        #[cfg(not(CONFIG_TIMESLICING_POLICY))]
        let slice_alarm_ticks = SLICE_ALARM_TICKS;
        let limit = if slice_alarm_ticks > 0 {
            slice_alarm_ticks.min(MAX_ALARM_TICKS)
        } else {
            MAX_ALARM_TICKS
        };
        let alarm = self.timeouts.next_deadline().unwrap_or(u64::MAX).min(now + limit);
        self.alarm = alarm;
        SysTimer::set_alarm(alarm);
    }

    /// Accounts elapsed time to the current thread, after timeouts have been handled.
    fn finish_tick(&mut self, now: u64) {
        let elapsed = now.saturating_sub(self.last_tick) as u32;
        self.last_tick = now;
        if let Some(current) = self.current {
            let slot = &self.slots[current.index()];
            let preemptible = slot.params.priority >= NUM_COOP_PRIORITIES as Priority && self.sched_lock == 0;
            if slot.state == State::Ready && preemptible && self.sched.on_tick(current, elapsed) {
                self.sched.rotate(current);
                self.yielding = true;
                #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
                self.slices.note_expired(current);
            }
        }
        self.program_alarm();
    }

    /// Changes a thread's effective priority, keeping its place right wherever it's queued. A
    /// wait list stays in order, because the next thread woken and the next inheritance both go
    /// by it.
    pub(crate) fn set_priority(&mut self, id: ThreadId, priority: Priority) {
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
            State::Free | State::Exited => {}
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

/// Where the port's `reschedule` gets its orders.
#[unsafe(no_mangle)]
extern "C" fn hermes_pick_switch(out: *mut [*mut Context; 2]) -> bool {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let best = k.sched.peek();
    let next = match k.current {
        None => best,
        Some(id) => {
            let slot = &k.slots[id.index()];
            let current = preempt::Current {
                id,
                runnable: slot.state == State::Ready,
                may_be_preempted: k.yielding
                    || (slot.params.priority >= NUM_COOP_PRIORITIES as Priority && k.sched_lock == 0),
            };
            next_thread(current, best, ActiveScheduler::PREEMPTIVE || k.yielding)
        }
    };
    k.yielding = false;
    let Some(next) = next else {
        return false;
    };
    #[cfg(CONFIG_STACK_SENTINEL)]
    if let Some(id) = k.current {
        check_stack(&k.slots[id.index()], id);
    }
    let from = k.current.map_or(BOOT_CONTEXT, |id| id.index());
    #[cfg(CONFIG_TELEMETRY)]
    crate::telemetry::on_switch(k.current, next);
    #[cfg(CONFIG_TRACING)]
    crate::tracing::on_switch(k.current, next);
    #[cfg(CONFIG_THREAD_RUNTIME_STATS)]
    k.count_usage(k.current, next);
    #[cfg(CONFIG_TIMESLICING_POLICY)]
    k.choose_slice(next);
    k.current = Some(next);
    k.sched.on_switch(next);
    // The time since the last alarm was someone else's, and a fresh slice mustn't pay for it.
    k.last_tick = SysTimer::now();
    Cpu::set_stack_limit(stack_limit(&k.slots[next.index()]));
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
    end_current(ThreadEnd::Exited(code));
    let _guard = KernelGuard::lock();
    Cpu::reschedule();
    unreachable!("exited thread was rescheduled");
}

/// Marks the current thread finished. It keeps running until the next reschedule, which the
/// caller has to do, with interrupts masked and no more use of this thread's user state.
pub(crate) fn end_current(end: ThreadEnd) {
    let mut guard = KernelGuard::lock();
    let id = kernel(&mut guard).current();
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
    k.timeouts.cancel(Kernel::timeout_id(id));
    #[cfg(CONFIG_USERSPACE)]
    if let Some(user) = k.slots[id.index()].user {
        crate::domain::thread_ended(&mut guard.token, user.domain, user.own_stack);
        crate::ipc::thread_ended(guard, id);
    }
}

/// Ends another thread, wherever it is. Any kernel call it was making just stops, so this is only
/// for threads that are in user mode or blocked waiting for something that will never need them
/// again. Mutexes it had are let go.
#[cfg(CONFIG_USERSPACE)]
pub(crate) fn kill(id: ThreadId) {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    assert!(k.current != Some(id), "a thread can't kill itself");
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
        State::Ready => {}
    }
    finish(&mut guard, id, ThreadEnd::Killed);
    if let Some(mutex) = mutex {
        crate::sync::mutex_waiter_left(&mut guard, mutex);
    }
    crate::sync::futex_thread_killed(&mut guard, id);
    // A system call can be stopped part way through. Today only a zbus publish holds a mutex across
    // anything that can be interrupted, and what it was protecting is a message any bytes will do for.
    Mutex::release_all_held(&mut guard, id);
}

/// How the thread finished, if it has.
#[cfg(any(CONFIG_USERSPACE, CONFIG_DYNAMIC_THREAD))]
pub(crate) fn end_of(id: ThreadId) -> Option<ThreadEnd> {
    let mut guard = KernelGuard::lock();
    let slot = &kernel(&mut guard).slots[id.index()];
    if slot.state == State::Exited { slot.end } else { None }
}

/// Gives a finished thread's slot back, after which its stacks can go as well.
#[cfg(any(CONFIG_USERSPACE, CONFIG_DYNAMIC_THREAD))]
pub(crate) fn reap(id: ThreadId) {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    assert!(k.current != Some(id), "a thread can't free its own stack");
    let slot = &mut k.slots[id.index()];
    assert!(slot.state == State::Exited, "reaping a live thread");
    *slot = Slot::new();
}

/// The thread running now, if the scheduler has started. Says nothing about an interrupt handler
/// that's running on top of it.
#[cfg(CONFIG_LOG)]
pub(crate) fn current_or_none(guard: &mut KernelGuard) -> Option<ThreadId> {
    kernel(guard).current
}

/// Whether threads have started running.
#[cfg(CONFIG_DEMAND_PAGING)]
pub(crate) fn scheduler_running(guard: &mut KernelGuard) -> bool {
    kernel(guard).current.is_some()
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

/// The idle thread's slot, as it's the first to start.
#[cfg(CONFIG_CPU_LOAD)]
pub(crate) const IDLE_THREAD: ThreadId = ThreadId(0);

/// True if it's the idle thread running, or which an interrupt handler has interrupted.
#[cfg(CONFIG_CPU_LOAD)]
pub(crate) fn idle_is_current(guard: &mut KernelGuard) -> bool {
    kernel(guard).current == Some(IDLE_THREAD)
}

/// A thread declared in a static with `thread!`.
pub struct Thread {
    entry: fn(),
    stack: fn() -> (*mut u8, usize),
    priority: Priority,
    id: AtomicU16,
    #[cfg(CONFIG_USERSPACE)]
    user: Option<UserSpec>,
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

    /// How the thread finished, once it has.
    pub fn end(&'static self) -> Option<ThreadEnd> {
        let id = self.id.load(Ordering::Relaxed);
        if id == NO_THREAD {
            return None;
        }
        let mut guard = KernelGuard::lock();
        let slot = &kernel(&mut guard).slots[id as usize];
        if slot.state == State::Exited { slot.end } else { None }
    }

    /// Ends a user thread, wherever it's got to, as if it had faulted. Nothing can be done for what
    /// it had already been given: a message or a semaphore's unit handed to it just before this,
    /// which it hadn't got back to user mode with, is lost.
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

    /// Makes the thread runnable. A thread that has exited can be started again.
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
        let k = kernel(&mut guard);
        let existing = self.id.load(Ordering::Relaxed);
        if existing != NO_THREAD {
            let slot = &mut k.slots[existing as usize];
            assert!(slot.state == State::Exited, "thread is already running");
            slot.state = State::Free;
        }
        assert!(self.priority < IDLE_PRIORITY || self.is_idle(), "priority out of range");
        let id = spawn(k, self.entry, stack, size, self.priority, deadline);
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

    /// True once the thread has run to completion, or was never started.
    pub fn is_finished(&'static self) -> bool {
        let id = self.id.load(Ordering::Relaxed);
        if id == NO_THREAD {
            return true;
        }
        let mut guard = KernelGuard::lock();
        kernel(&mut guard).slots[id as usize].state == State::Exited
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
    slot.params = ThreadParams { priority, deadline };
    slot.blocked_on = None;
    slot.held = None;
    #[cfg(CONFIG_THREAD_LOCAL_STORAGE)]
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
pub(crate) fn spawn_user(user: UserEntry, kernel_stack: (*mut u8, usize), priority: Priority) -> ThreadId {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let id = spawn(k, unreachable_entry, kernel_stack.0, kernel_stack.1, priority, None);
    set_user_entry(&mut guard, id, user);
    reschedule_unless_isr();
    id
}

#[cfg(CONFIG_USERSPACE)]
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
    };
    Some(ThreadInfo {
        status,
        priority: slot.params.priority,
        is_current: k.current == Some(ThreadId(index as u16)),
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

/// Gives the CPU to another runnable thread of equal priority, if there is one.
pub fn yield_now() {
    assert!(!crate::irq::in_isr(), "yield in an interrupt handler");
    crate::sync::assert_no_spinlock_held();
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let id = k.current();
    k.sched.rotate(id);
    k.yielding = true;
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
    Cpu::reschedule();
}

/// Stops other threads from preempting this one until [`sched_unlock`]. Nests.
pub fn sched_lock() {
    let mut guard = KernelGuard::lock();
    kernel(&mut guard).sched_lock += 1;
}

pub fn sched_unlock() {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    k.sched_lock = k.sched_lock.checked_sub(1).expect("sched_unlock without sched_lock");
    if k.sched_lock == 0 {
        Cpu::reschedule();
    }
}

static IDLE_STACK: Stack<{ hermes_config::IDLE_STACK_SIZE as usize }> = Stack::new();
static MAIN_STACK: Stack<{ hermes_config::MAIN_STACK_SIZE as usize }> = Stack::new();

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
            k.yielding = true;
            Cpu::reschedule();
        }
    }
}

fn main_thread() {
    #[cfg(CONFIG_WORKQUEUE)]
    crate::workq::init();
    #[cfg(CONFIG_LOG)]
    crate::log::init();
    #[cfg(CONFIG_TELEMETRY)]
    crate::telemetry::init();
    crate::device::run_level(InitLevel::PostKernel);
    crate::device::run_level(InitLevel::Application);
    crate::device::boot_finished();
    #[cfg(CONFIG_LOADER_AUTOSTART)]
    crate::loader::start_embedded();
    crate::hermes_app_main();
}

fn on_timer_irq() {
    let mut guard = KernelGuard::lock();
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

/// Starts the scheduler. Never returns: the boot flow's stack is abandoned.
pub(crate) fn start() -> ! {
    SysTimer::init();
    crate::irq::connect(SysTimer::LINE, 0, on_timer_irq).expect("the timer's line is taken");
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
    k.last_tick = SysTimer::now();
    k.program_alarm();
    Cpu::reschedule();
    unreachable!("scheduler returned to boot");
}
