//! Threads, scheduling and blocking.

use crate::lock::{KCell, KernelGuard};
use crate::time::Timeout;
use crate::{Arch, Cpu};
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU16, Ordering};
use hermes_arch_api::Context;
use hermes_config::{MAX_THREADS, NUM_COOP_PRIORITIES, NUM_PRIORITIES};
use hermes_drivers::timer::{SysTimer, Timer};
use hermes_kcore::list::{IdList, Links};
use hermes_kcore::preempt::{self, next_thread};
#[cfg(any(CONFIG_SCHED_BITMAP, CONFIG_SCHED_EDF, CONFIG_SCHED_FIFO))]
use hermes_kcore::sched;
use hermes_kcore::sched::Scheduler;
use hermes_kcore::timeout::{TimeoutId, TimeoutQueue};
use hermes_kcore::{Instant, Priority, ThreadId, ThreadParams};

const THREADS: usize = MAX_THREADS as usize;
#[cfg(CONFIG_SCHED_BITMAP)]
const LEVELS: usize = NUM_PRIORITIES as usize;

#[cfg(CONFIG_WORKQUEUE)]
const TIMEOUT_SLOTS: usize = THREADS + hermes_config::MAX_DELAYABLE_WORK as usize;
#[cfg(not(CONFIG_WORKQUEUE))]
const TIMEOUT_SLOTS: usize = THREADS;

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Free,
    Ready,
    Blocked,
    Exited,
}

/// A wait list a blocked thread is on, needed to take it off again on timeout.
#[derive(Clone, Copy)]
struct WaitOn(*const WaitList);

#[derive(Clone, Copy)]
struct Slot {
    state: State,
    params: ThreadParams,
    base_priority: Priority,
    wait_on: Option<WaitOn>,
    timed_out: bool,
    mutexes_held: u16,
    entry: Option<fn()>,
    stack_bottom: usize,
}

impl Slot {
    const fn new() -> Self {
        Self {
            state: State::Free,
            params: ThreadParams::priority(0),
            base_priority: 0,
            wait_on: None,
            timed_out: false,
            mutexes_held: 0,
            entry: None,
            stack_bottom: 0,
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
            let deadline = SysTimer::now() + ticks.max(1);
            self.timeouts.arm(Self::timeout_id(id), deadline);
            self.program_alarm();
        }
    }

    /// Readies a blocked thread, cancelling its timeout. Doesn't touch any wait list.
    fn unblock(&mut self, id: ThreadId) {
        self.timeouts.cancel(Self::timeout_id(id));
        self.slots[id.index()].wait_on = None;
        self.make_ready(id);
    }

    /// Wakes the most urgent waiter on `list`, if any.
    pub(crate) fn wake_one(&mut self, list: &mut WaitList) -> Option<ThreadId> {
        let id = list.0.pop_front(&mut self.wait_links)?;
        self.unblock(id);
        Some(id)
    }

    /// A thread's timeout ran out: take it off whatever it waits on and ready it.
    fn expire_thread(&mut self, id: ThreadId) {
        if let Some(WaitOn(list)) = self.slots[id.index()].wait_on {
            // SAFETY: wait lists live in statics, and we hold the kernel lock. This is
            // the only reference to the list while it's alive.
            let list = unsafe { &mut *list.cast_mut() };
            list.0.remove(&mut self.wait_links, id);
            self.slots[id.index()].timed_out = true;
        }
        self.unblock(id);
    }

    pub(crate) fn arm_timeout(&mut self, slot: usize, ticks: u64) {
        let deadline = SysTimer::now() + ticks.max(1);
        self.timeouts.arm(TimeoutId((THREADS + slot) as u16), deadline);
        self.program_alarm();
    }

    pub(crate) fn cancel_timeout(&mut self, slot: usize) -> bool {
        self.timeouts.cancel(TimeoutId((THREADS + slot) as u16))
    }

    #[cfg(CONFIG_WORKQUEUE)]
    pub(crate) fn timeout_armed(&self, slot: usize) -> bool {
        self.timeouts.is_pending(TimeoutId((THREADS + slot) as u16))
    }

    fn program_alarm(&mut self) {
        let now = SysTimer::now();
        let limit = if SLICE_ALARM_TICKS > 0 {
            SLICE_ALARM_TICKS.min(MAX_ALARM_TICKS)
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
            }
        }
        self.program_alarm();
    }

    /// Raises `owner` to at least `priority`, for priority inheritance.
    pub(crate) fn boost(&mut self, owner: ThreadId, priority: Priority) {
        let slot = &mut self.slots[owner.index()];
        if priority < slot.params.priority {
            slot.params.priority = priority;
            if slot.state == State::Ready {
                let params = slot.params;
                self.sched.update(owner, params);
            }
        }
    }

    pub(crate) fn mutex_acquired(&mut self, id: ThreadId) {
        self.slots[id.index()].mutexes_held += 1;
    }

    /// Drops any inherited priority once the thread holds no more mutexes. Holding
    /// the boost until the last one is released is conservative, but can't invert.
    pub(crate) fn mutex_released(&mut self, id: ThreadId) {
        let slot = &mut self.slots[id.index()];
        slot.mutexes_held -= 1;
        if slot.mutexes_held == 0 && slot.params.priority != slot.base_priority {
            slot.params.priority = slot.base_priority;
            let params = slot.params;
            if slot.state == State::Ready {
                self.sched.update(id, params);
            }
        }
    }

    pub(crate) fn priority_of(&self, id: ThreadId) -> Priority {
        self.slots[id.index()].params.priority
    }
}

/// A list of threads blocked on something, most urgent first.
pub struct WaitList(IdList);

impl WaitList {
    pub const fn new() -> Self {
        Self(IdList::new())
    }
}

impl Default for WaitList {
    fn default() -> Self {
        Self::new()
    }
}

/// Blocks the current thread on `list` and reports how the wait ended.
pub(crate) fn wait(mut guard: KernelGuard, list: &KCell<WaitList>, timeout: Timeout) -> Result<(), WaitError> {
    if timeout == Timeout::NoWait {
        return Err(WaitError::WouldBlock);
    }
    assert!(!crate::irq::in_isr(), "blocking call in an interrupt handler");
    let list = list.get(&mut guard.token) as *mut WaitList;
    let k = kernel(&mut guard);
    // SAFETY: `list` came from a live KCell, and the lock is still held.
    k.block_current(Some(unsafe { &mut *list }), timeout);
    let id = k.current();
    Cpu::reschedule();
    if kernel(&mut guard).slots[id.index()].timed_out {
        Err(WaitError::TimedOut)
    } else {
        Ok(())
    }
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
    k.current = Some(next);
    k.sched.on_switch(next);
    // SAFETY: the port passes a valid out-pointer.
    unsafe { *out = [context_of(from), context_of(next.index())] };
    true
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
    let entry = {
        let mut guard = KernelGuard::lock();
        kernel(&mut guard).slots[id.index()].entry
    };
    entry.expect("thread has no entry point")();
    exit_current();
}

fn exit_current() -> ! {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let id = k.current();
    k.sched.remove(id);
    k.slots[id.index()].state = State::Exited;
    k.timeouts.cancel(Kernel::timeout_id(id));
    Cpu::reschedule();
    unreachable!("exited thread was rescheduled");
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

/// A thread declared in a static with `thread!`.
pub struct Thread {
    entry: fn(),
    stack: fn() -> (*mut u8, usize),
    priority: Priority,
    id: AtomicU16,
}

impl Thread {
    pub const fn new(entry: fn(), stack: fn() -> (*mut u8, usize), priority: Priority) -> Self {
        Self {
            entry,
            stack,
            priority,
            id: AtomicU16::new(NO_THREAD),
        }
    }

    /// Makes the thread runnable. A thread that has exited can be started again.
    pub fn start(&'static self) {
        self.start_with_deadline(None);
    }

    /// As [`Thread::start`], with a deadline for earliest-deadline-first scheduling.
    pub fn start_with_deadline(&'static self, deadline: Option<Instant>) {
        let (stack, size) = (self.stack)();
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
    #[cfg(CONFIG_STACK_SENTINEL)]
    // SAFETY: the static stack is at least a word long and owned by this thread.
    unsafe {
        stack.cast::<usize>().write_volatile(STACK_CANARY)
    };
    let slot = &mut k.slots[id.index()];
    slot.entry = Some(entry);
    slot.stack_bottom = stack as usize;
    slot.base_priority = priority;
    slot.params = ThreadParams { priority, deadline };
    slot.mutexes_held = 0;
    // SAFETY: the stack is exclusively this thread's, and it isn't running yet.
    unsafe { *context_of(id.index()) = Cpu::init_context(stack.add(size), id.index()) };
    k.make_ready(id);
    id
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
            $crate::thread::Thread::new($entry, region, $priority)
        };
    };
}

/// Gives the CPU to another runnable thread of equal priority, if there is one.
pub fn yield_now() {
    assert!(!crate::irq::in_isr(), "yield in an interrupt handler");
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
            kernel(&mut guard).expire_thread(ThreadId(timeout.0));
        } else {
            #[cfg(CONFIG_WORKQUEUE)]
            crate::workq::on_delay_expired(index - THREADS);
        }
    }
    kernel(&mut guard).finish_tick(now);
}

/// Starts the scheduler. Never returns: the boot flow's stack is abandoned.
pub(crate) fn start() -> ! {
    SysTimer::init();
    crate::irq::connect(SysTimer::LINE, 0, on_timer_irq).expect("the timer's line is taken");

    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    let (stack, size) = IDLE_STACK.region();
    spawn(k, idle_main, stack, size, IDLE_PRIORITY, None);
    let (stack, size) = MAIN_STACK.region();
    spawn(
        k,
        main_thread,
        stack,
        size,
        hermes_config::MAIN_THREAD_PRIORITY as Priority,
        None,
    );
    k.last_tick = SysTimer::now();
    k.program_alarm();
    Cpu::reschedule();
    unreachable!("scheduler returned to boot");
}
