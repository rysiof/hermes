//! Work queues: deferring work out of interrupt handlers and into a thread.
//!
//! Without multithreading there is one queue and no thread, and the main loop
//! drains it with [`run_pending`].
//!
//! A queue's thread yields after each item while more are waiting, so its equals get a turn, unless its
//! [`WorkQueueConfig`] says `no_yield`, as Zephyr's do. With `CONFIG_WORKQUEUE_WORK_TIMEOUT`, a queue with a
//! `work_timeout_ms` times each item, and one that runs longer is reported and its queue's thread ended,
//! as Zephyr's `work_timeout_handler` does: nothing that queue was given runs after it, and items still queued
//! behind it stay pending, as they do in Zephyr. An item that has returned by the time the timer looks, though
//! its thread is still waiting for the kernel lock to say so, didn't run too long.

use crate::lock::{KCell, KernelGuard};
use crate::time::millis_to_ticks;
use hermes_config::MAX_DELAYABLE_WORK;
use hermes_kcore::work::{Cancel, Submit, WorkState};

#[cfg(CONFIG_MULTITHREADING)]
use crate::thread::{self, Stack, Thread, WaitList};
#[cfg(CONFIG_MULTITHREADING)]
use crate::time::Timeout;
#[cfg(CONFIG_MULTITHREADING)]
use hermes_kcore::ThreadId;

struct WorkInner {
    state: WorkState,
    next: Option<&'static Work>,
    queue: Option<&'static WorkQueue>,
}

/// A deferred function call. Declare it in a static.
pub struct Work {
    inner: KCell<WorkInner>,
    handler: fn(),
}

/// Why a cancel couldn't complete.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CancelError {
    /// Called from the item's own handler, or the queue's thread, where waiting for
    /// the handler to finish would deadlock.
    WouldDeadlock,
}

impl Work {
    pub const fn new(handler: fn()) -> Self {
        Self {
            inner: KCell::new(WorkInner {
                state: WorkState::Idle,
                next: None,
                queue: None,
            }),
            handler,
        }
    }

    /// Submits to the system queue. Safe from interrupt handlers.
    pub fn submit(&'static self) -> Submit {
        self.submit_to(&SYSTEM_QUEUE)
    }

    /// Submits to a queue. Safe from interrupt handlers. A queued item stays where it
    /// is, and an item that's running reruns on the queue it's running on.
    pub fn submit_to(&'static self, queue: &'static WorkQueue) -> Submit {
        let mut guard = KernelGuard::lock();
        self.submit_locked(queue, &mut guard)
    }

    /// As [`Work::submit_to`], under a hold of the lock the caller has.
    pub(crate) fn submit_locked(&'static self, queue: &'static WorkQueue, guard: &mut KernelGuard) -> Submit {
        let inner = self.inner.get(&mut guard.token);
        let result = inner.state.submit();
        if result == Submit::Enqueue {
            inner.queue = Some(queue);
            queue.push(self, guard);
            #[cfg(CONFIG_MULTITHREADING)]
            queue.wake_thread(guard);
        }
        result
    }

    /// The queue it's on, if it's waiting there to run, whether or not it's running now as well.
    #[cfg(all(CONFIG_POLL, CONFIG_MULTITHREADING))]
    pub(crate) fn queued_on(&'static self, guard: &mut KernelGuard) -> Option<&'static WorkQueue> {
        let inner = self.inner.get(&mut guard.token);
        matches!(inner.state, WorkState::Queued | WorkState::Requeued)
            .then_some(inner.queue)
            .flatten()
    }

    /// True while queued or running.
    pub fn is_pending(&'static self) -> bool {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).state.is_pending()
    }

    /// Stops the item from running again, without waiting for a current run to
    /// finish. Safe from interrupt handlers. Returns true if it's still running.
    pub fn cancel(&'static self) -> bool {
        let mut guard = KernelGuard::lock();
        self.cancel_locked(&mut guard) == Cancel::Running
    }

    fn cancel_locked(&'static self, guard: &mut KernelGuard) -> Cancel {
        let inner = self.inner.get(&mut guard.token);
        let result = inner.state.cancel();
        let queue = inner.queue;
        if result == Cancel::Dequeue {
            queue.expect("queued work has a queue").unlink(self, guard);
        }
        result
    }

    /// Cancels, and returns only when the handler isn't running. Thread context only.
    #[cfg(CONFIG_MULTITHREADING)]
    pub fn cancel_sync(&'static self) -> Result<(), CancelError> {
        loop {
            let mut guard = KernelGuard::lock();
            if self.cancel_locked(&mut guard) != Cancel::Running {
                return Ok(());
            }
            let queue = self
                .inner
                .get(&mut guard.token)
                .queue
                .expect("running work has a queue");
            if queue.is_own_thread(&mut guard) {
                return Err(CancelError::WouldDeadlock);
            }
            queue.wait_for_progress(guard);
        }
    }
}

/// How a queue's thread behaves: `k_work_queue_config`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WorkQueueConfig {
    /// Don't yield between items, even with more waiting.
    pub no_yield: bool,
    /// Longest an item may run, in milliseconds, before the queue's thread is ended; 0 for no limit.
    /// Only with `CONFIG_WORKQUEUE_WORK_TIMEOUT`, as in Zephyr: without it, a queue doesn't keep one.
    #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
    pub work_timeout_ms: u32,
}

impl WorkQueueConfig {
    pub const DEFAULT: Self = Self {
        no_yield: false,
        #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
        work_timeout_ms: 0,
    };
}

impl Default for WorkQueueConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

struct QueueInner {
    head: Option<&'static Work>,
    tail: Option<&'static Work>,
    /// Items submitted and finished so far, so flush knows when it's caught up.
    enqueued: u64,
    finished: u64,
    #[cfg(CONFIG_MULTITHREADING)]
    thread: Option<ThreadId>,
    /// The handler that's running, while it's timed.
    #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
    timing: Option<fn()>,
    /// The handler that ran too long, which ended the queue.
    #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
    overran: Option<fn()>,
}

/// A queue of work items, run in order by one thread.
pub struct WorkQueue {
    inner: KCell<QueueInner>,
    #[cfg(CONFIG_MULTITHREADING)]
    idle_thread: KCell<WaitList>,
    #[cfg(CONFIG_MULTITHREADING)]
    progress: KCell<WaitList>,
    #[cfg(CONFIG_MULTITHREADING)]
    thread: Option<&'static Thread>,
    #[cfg(CONFIG_MULTITHREADING)]
    config: WorkQueueConfig,
    /// Its timeout slot, for timing items.
    #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
    slot: KCell<Option<usize>>,
    /// The item being timed has returned. Set before the thread asks for the kernel lock again, which with
    /// SMP it can wait for while the timer's interrupt on another CPU holds it: an item done by then isn't
    /// one that ran too long.
    #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
    returned: core::sync::atomic::AtomicBool,
}

impl WorkQueue {
    #[cfg(CONFIG_MULTITHREADING)]
    pub const fn new(thread: &'static Thread) -> Self {
        Self::with_config(thread, WorkQueueConfig::DEFAULT)
    }

    /// A queue that behaves as `config` says: `k_work_queue_start`'s configuration.
    #[cfg(CONFIG_MULTITHREADING)]
    pub const fn with_config(thread: &'static Thread, config: WorkQueueConfig) -> Self {
        Self {
            inner: KCell::new(QueueInner {
                head: None,
                tail: None,
                enqueued: 0,
                finished: 0,
                thread: None,
                #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
                timing: None,
                #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
                overran: None,
            }),
            idle_thread: KCell::new(WaitList::new()),
            progress: KCell::new(WaitList::new()),
            thread: Some(thread),
            config,
            #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
            slot: KCell::new(None),
            #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
            returned: core::sync::atomic::AtomicBool::new(false),
        }
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    const fn new_polled() -> Self {
        Self {
            inner: KCell::new(QueueInner {
                head: None,
                tail: None,
                enqueued: 0,
                finished: 0,
            }),
        }
    }

    fn push(&'static self, work: &'static Work, guard: &mut KernelGuard) {
        let inner = self.inner.get(&mut guard.token);
        let tail = inner.tail.replace(work);
        inner.enqueued += 1;
        match tail {
            Some(tail) => tail.inner.get(&mut guard.token).next = Some(work),
            None => self.inner.get(&mut guard.token).head = Some(work),
        }
    }

    fn unlink(&'static self, work: &'static Work, guard: &mut KernelGuard) {
        let mut previous: Option<&'static Work> = None;
        let mut cursor = self.inner.get(&mut guard.token).head;
        while let Some(item) = cursor {
            let next = item.inner.get(&mut guard.token).next;
            if core::ptr::eq(item, work) {
                match previous {
                    Some(p) => p.inner.get(&mut guard.token).next = next,
                    None => self.inner.get(&mut guard.token).head = next,
                }
                let inner = self.inner.get(&mut guard.token);
                if inner.tail.is_some_and(|t| core::ptr::eq(t, work)) {
                    inner.tail = previous;
                }
                // A cancelled item counts as done, so flush doesn't wait for it.
                inner.finished += 1;
                work.inner.get(&mut guard.token).next = None;
                return;
            }
            previous = Some(item);
            cursor = next;
        }
        panic!("queued work item isn't on its queue");
    }

    fn pop(&'static self, guard: &mut KernelGuard) -> Option<&'static Work> {
        let inner = self.inner.get(&mut guard.token);
        let work = inner.head?;
        let next = work.inner.get(&mut guard.token).next;
        let inner = self.inner.get(&mut guard.token);
        inner.head = next;
        if next.is_none() {
            inner.tail = None;
        }
        let item = work.inner.get(&mut guard.token);
        item.next = None;
        item.state.start();
        Some(work)
    }

    /// Records a finished run, putting the item back if it was submitted meanwhile.
    fn finish(&'static self, work: &'static Work, guard: &mut KernelGuard) {
        if work.inner.get(&mut guard.token).state.finish() {
            self.push(work, guard);
        }
        self.inner.get(&mut guard.token).finished += 1;
    }

    /// Runs one item, if there is one. Returns whether it did.
    fn run_one(&'static self) -> bool {
        let mut guard = KernelGuard::lock();
        let Some(work) = self.pop(&mut guard) else {
            return false;
        };
        #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
        self.start_timing(&mut guard, work.handler);
        drop(guard);
        (work.handler)();
        #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
        self.returned.store(true, core::sync::atomic::Ordering::Release);
        // The timer's interrupt, as if it came in just here.
        #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT_TEST_HOOK)]
        {
            use crate::Arch;
            let key = crate::Cpu::irq_lock();
            crate::irq::direct_header();
            Delayed::expired(self);
            crate::irq::direct_footer(false);
            crate::Cpu::irq_unlock(key);
        }
        let mut guard = KernelGuard::lock();
        #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
        self.stop_timing(&mut guard);
        self.finish(work, &mut guard);
        true
    }
}

#[cfg(CONFIG_MULTITHREADING)]
impl WorkQueue {
    /// Starts the queue's thread. The system queue is started during boot.
    pub fn start(&'static self) {
        self.thread.expect("multithreaded queues have a thread").start();
    }

    fn wake_thread(&'static self, guard: &mut KernelGuard) {
        let list = self.idle_thread.get(&mut guard.token) as *mut WaitList;
        let k = thread::kernel(guard);
        // SAFETY: `list` came from a live KCell and the lock is still held.
        if k.wake_one(unsafe { &mut *list }).is_some() {
            thread::reschedule_unless_isr();
        }
    }

    fn is_own_thread(&'static self, guard: &mut KernelGuard) -> bool {
        let own = self.inner.get(&mut guard.token).thread;
        own == Some(thread::kernel(guard).current())
    }

    /// Blocks until the queue's thread finishes an item.
    fn wait_for_progress(&'static self, guard: KernelGuard) {
        // A timeout can't race with the wake: both happen under the lock.
        let _ = thread::wait(guard, &self.progress, Timeout::Forever);
    }

    fn notify_progress(&'static self, guard: &mut KernelGuard) {
        let list = self.progress.get(&mut guard.token) as *mut WaitList;
        let k = thread::kernel(guard);
        // SAFETY: `list` came from a live KCell and the lock is still held.
        while k.wake_one(unsafe { &mut *list }).is_some() {}
    }

    /// Waits for everything submitted before this call to finish. Thread context only,
    /// and not from the queue's own thread.
    pub fn flush(&'static self) -> Result<(), CancelError> {
        let mut guard = KernelGuard::lock();
        if self.is_own_thread(&mut guard) {
            return Err(CancelError::WouldDeadlock);
        }
        let target = self.inner.get(&mut guard.token).enqueued;
        loop {
            if self.inner.get(&mut guard.token).finished >= target {
                return Ok(());
            }
            self.wait_for_progress(guard);
            guard = KernelGuard::lock();
        }
    }

    /// The handler that ran for longer than the queue's `work_timeout_ms`, ending its thread, if one has.
    #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
    pub fn overran(&'static self) -> Option<fn()> {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).overran
    }

    #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
    fn start_timing(&'static self, guard: &mut KernelGuard, handler: fn()) {
        if self.config.work_timeout_ms == 0 {
            return;
        }
        let slot = delay_slot(guard, self, &self.slot);
        self.inner.get(&mut guard.token).timing = Some(handler);
        self.returned.store(false, core::sync::atomic::Ordering::Relaxed);
        arm_delay(guard, slot, millis_to_ticks(u64::from(self.config.work_timeout_ms)));
    }

    #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
    fn stop_timing(&'static self, guard: &mut KernelGuard) {
        if self.config.work_timeout_ms == 0 {
            return;
        }
        self.inner.get(&mut guard.token).timing = None;
        let slot = delay_slot(guard, self, &self.slot);
        cancel_delay(guard, slot);
    }

    /// The body of a queue's thread.
    pub fn run(&'static self) {
        {
            let mut guard = KernelGuard::lock();
            let me = thread::kernel(&mut guard).current();
            self.inner.get(&mut guard.token).thread = Some(me);
        }
        loop {
            if self.run_one() {
                let mut guard = KernelGuard::lock();
                self.notify_progress(&mut guard);
                let more = self.inner.get(&mut guard.token).head.is_some();
                // Equals get a turn between items, unless told otherwise. A reschedule is with the lock.
                if more && !self.config.no_yield {
                    drop(guard);
                    thread::yield_now();
                } else {
                    thread::reschedule_unless_isr();
                }
                continue;
            }
            let mut guard = KernelGuard::lock();
            if self.inner.get(&mut guard.token).head.is_none() {
                let _ = thread::wait(guard, &self.idle_thread, Timeout::Forever);
            }
        }
    }
}

/// The timer's interrupt found an item running past its queue's `work_timeout_ms`: it's reported, and
/// the queue's thread is ended, wherever it's got to, as Zephyr's `k_thread_abort` of it does.
#[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
impl Delayed for WorkQueue {
    fn expired(&'static self) {
        let mut guard = KernelGuard::lock();
        let inner = self.inner.get(&mut guard.token);
        let Some(handler) = inner.timing.take() else {
            return;
        };
        // It came back just as the time ran out, and is waiting for the lock to say so.
        if self.returned.load(core::sync::atomic::Ordering::Acquire) {
            return;
        }
        inner.overran = Some(handler);
        let id = inner.thread.expect("a queue running an item has a thread");
        crate::println!(
            "workq: queue {:p} blocked by work with handler {:p}: its thread is ended",
            self,
            handler as *const ()
        );
        thread::kill(id);
        thread::reschedule_unless_isr();
    }
}

/// Declares a work queue with its own thread:
/// `workqueue!(NET_Q, stack = 4096, priority = 3);`, or with a [`WorkQueueConfig`] after that:
/// `workqueue!(NET_Q, stack = 4096, priority = 3, config = WorkQueueConfig { no_yield: true, ..WorkQueueConfig::DEFAULT });`
#[macro_export]
macro_rules! workqueue {
    ($name:ident, stack = $stack:expr, priority = $priority:expr) => {
        $crate::workqueue!(
            $name,
            stack = $stack,
            priority = $priority,
            config = $crate::workq::WorkQueueConfig::DEFAULT
        );
    };
    ($name:ident, stack = $stack:expr, priority = $priority:expr, config = $config:expr) => {
        static $name: $crate::workq::WorkQueue = {
            fn entry() {
                $name.run();
            }
            $crate::thread!(THREAD, stack = $stack, priority = $priority, entry);
            $crate::workq::WorkQueue::with_config(&THREAD, $config)
        };
    };
}

/// A work item that runs after a delay.
pub struct DelayableWork {
    work: Work,
    slot: KCell<Option<usize>>,
}

const DELAY_SLOTS: usize = MAX_DELAYABLE_WORK as usize;

/// Something with one of the work queues' timeout slots: a [`DelayableWork`], or a triggered one's timeout.
pub(crate) trait Delayed: Sync {
    /// Its time is up. From the timer's interrupt with the kernel lock held, and no borrow of the
    /// kernel, as submitting takes it again.
    fn expired(&'static self);

    /// What it polls for is ready, as for `expired`. Only a triggered work item polls.
    #[cfg(all(CONFIG_POLL, CONFIG_MULTITHREADING))]
    fn triggered(&'static self) {}
}

impl Delayed for DelayableWork {
    fn expired(&'static self) {
        self.work.submit();
    }
}

/// What has a timeout slot. Only a [`DelayableWork`] can without triggered work or work timeouts, and then
/// the table holds plain pointers, not trait objects, at half the size.
#[cfg(any(all(CONFIG_POLL, CONFIG_MULTITHREADING), CONFIG_WORKQUEUE_WORK_TIMEOUT))]
pub(crate) type DelayItem = &'static dyn Delayed;
#[cfg(not(any(all(CONFIG_POLL, CONFIG_MULTITHREADING), CONFIG_WORKQUEUE_WORK_TIMEOUT)))]
pub(crate) type DelayItem = &'static DelayableWork;

struct DelayTable {
    items: [Option<DelayItem>; DELAY_SLOTS],
    used: usize,
}

static DELAYS: KCell<DelayTable> = KCell::new(DelayTable {
    items: [None; DELAY_SLOTS],
    used: 0,
});

impl DelayableWork {
    pub const fn new(handler: fn()) -> Self {
        Self {
            work: Work::new(handler),
            slot: KCell::new(None),
        }
    }

    /// The timeout slot belonging to this item, assigned on first use.
    fn slot(&'static self, guard: &mut KernelGuard) -> usize {
        delay_slot(guard, self, &self.slot)
    }

    /// Submits to the system queue after `ms` milliseconds, replacing any delay
    /// already pending. Safe from interrupt handlers.
    pub fn schedule(&'static self, ms: u64) {
        let mut guard = KernelGuard::lock();
        let slot = self.slot(&mut guard);
        arm_delay(&mut guard, slot, millis_to_ticks(ms));
    }

    /// Cancels a pending delay or queued run. Returns true if a run is in progress.
    pub fn cancel(&'static self) -> bool {
        let mut guard = KernelGuard::lock();
        let slot = self.slot(&mut guard);
        cancel_delay(&mut guard, slot);
        drop(guard);
        self.work.cancel()
    }

    /// Cancels, and returns only when the handler isn't running. Thread context only.
    #[cfg(CONFIG_MULTITHREADING)]
    pub fn cancel_sync(&'static self) -> Result<(), CancelError> {
        let mut guard = KernelGuard::lock();
        let slot = self.slot(&mut guard);
        cancel_delay(&mut guard, slot);
        drop(guard);
        self.work.cancel_sync()
    }

    pub fn is_pending(&'static self) -> bool {
        let mut guard = KernelGuard::lock();
        let slot = self.slot(&mut guard);
        delay_pending(&mut guard, slot) || self.work.inner.get(&mut guard.token).state.is_pending()
    }
}

/// The timeout slot `item` keeps in `cached`, given it the first time.
pub(crate) fn delay_slot(guard: &mut KernelGuard, item: DelayItem, cached: &KCell<Option<usize>>) -> usize {
    if let Some(slot) = *cached.get(&mut guard.token) {
        return slot;
    }
    let table = DELAYS.get(&mut guard.token);
    assert!(table.used < DELAY_SLOTS, "CONFIG_MAX_DELAYABLE_WORK exceeded");
    let slot = table.used;
    table.items[slot] = Some(item);
    table.used += 1;
    *cached.get(&mut guard.token) = Some(slot);
    slot
}

/// What has the timeout slot `slot`.
#[cfg(all(CONFIG_POLL, CONFIG_MULTITHREADING))]
pub(crate) fn delayed_item(guard: &mut KernelGuard, slot: usize) -> DelayItem {
    DELAYS.get(&mut guard.token).items[slot].expect("a timeout slot in use has an item")
}

#[cfg(CONFIG_MULTITHREADING)]
pub(crate) fn arm_delay(guard: &mut KernelGuard, slot: usize, ticks: u64) {
    thread::kernel(guard).arm_timeout(slot, ticks);
}

#[cfg(CONFIG_MULTITHREADING)]
pub(crate) fn cancel_delay(guard: &mut KernelGuard, slot: usize) {
    thread::kernel(guard).cancel_timeout(slot);
}

#[cfg(CONFIG_MULTITHREADING)]
fn delay_pending(guard: &mut KernelGuard, slot: usize) -> bool {
    thread::kernel(guard).timeout_armed(slot)
}

/// A delay ran out; called from the timer interrupt.
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) fn on_delay_expired(slot: usize) {
    let item = {
        let mut guard = KernelGuard::lock();
        DELAYS.get(&mut guard.token).items[slot].expect("expired delay has an item")
    };
    item.expired();
}

#[cfg(not(CONFIG_MULTITHREADING))]
mod polled_delays {
    use super::*;
    use hermes_drivers::timer::{SysTimer, Timer};
    use hermes_kcore::timeout::{TimeoutId, TimeoutQueue};

    pub static TIMEOUTS: KCell<TimeoutQueue<DELAY_SLOTS>> = KCell::new(TimeoutQueue::new());

    pub fn arm(guard: &mut KernelGuard, slot: usize, ticks: u64) {
        let deadline = SysTimer::now() + ticks.max(1);
        let queue = TIMEOUTS.get(&mut guard.token);
        queue.arm(TimeoutId(slot as u16), deadline);
        if let Some(next) = queue.next_deadline() {
            SysTimer::set_alarm(next);
        }
    }
}

#[cfg(not(CONFIG_MULTITHREADING))]
fn arm_delay(guard: &mut KernelGuard, slot: usize, ticks: u64) {
    polled_delays::arm(guard, slot, ticks);
}

#[cfg(not(CONFIG_MULTITHREADING))]
fn cancel_delay(guard: &mut KernelGuard, slot: usize) {
    polled_delays::TIMEOUTS
        .get(&mut guard.token)
        .cancel(hermes_kcore::timeout::TimeoutId(slot as u16));
}

#[cfg(not(CONFIG_MULTITHREADING))]
fn delay_pending(guard: &mut KernelGuard, slot: usize) -> bool {
    polled_delays::TIMEOUTS
        .get(&mut guard.token)
        .is_pending(hermes_kcore::timeout::TimeoutId(slot as u16))
}

/// Without threads the timer interrupt moves expired delays onto the queue.
#[cfg(not(CONFIG_MULTITHREADING))]
pub(crate) fn on_timer() {
    use hermes_drivers::timer::{SysTimer, Timer};
    let mut guard = KernelGuard::lock();
    let now = SysTimer::now();
    while let Some(timeout) = polled_delays::TIMEOUTS.get(&mut guard.token).pop_expired(now) {
        let item = DELAYS.get(&mut guard.token).items[timeout.0 as usize].expect("expired delay has an item");
        item.expired();
    }
    if let Some(next) = polled_delays::TIMEOUTS.get(&mut guard.token).next_deadline() {
        SysTimer::set_alarm(next);
    }
}

#[cfg(CONFIG_MULTITHREADING)]
static SYSTEM_QUEUE: WorkQueue = {
    fn entry() {
        SYSTEM_QUEUE.run();
    }
    static STACK: Stack<{ hermes_config::SYSTEM_WORKQUEUE_STACK_SIZE as usize }> = Stack::new();
    fn region() -> (*mut u8, usize) {
        STACK.region()
    }
    static THREAD: Thread = Thread::new(entry, region, hermes_config::SYSTEM_WORKQUEUE_PRIORITY as u8);
    WorkQueue::with_config(
        &THREAD,
        WorkQueueConfig {
            no_yield: cfg!(CONFIG_SYSTEM_WORKQUEUE_NO_YIELD),
            #[cfg(CONFIG_WORKQUEUE_WORK_TIMEOUT)]
            work_timeout_ms: hermes_config::SYSTEM_WORKQUEUE_WORK_TIMEOUT_MS,
        },
    )
};

#[cfg(not(CONFIG_MULTITHREADING))]
static SYSTEM_QUEUE: WorkQueue = WorkQueue::new_polled();

/// The queue `Work::submit` uses.
pub fn system_queue() -> &'static WorkQueue {
    &SYSTEM_QUEUE
}

pub(crate) fn init() {
    #[cfg(CONFIG_MULTITHREADING)]
    SYSTEM_QUEUE.start();
}

/// Without threads: runs everything queued so far and returns how many items ran.
/// Call this from the main loop.
#[cfg(not(CONFIG_MULTITHREADING))]
pub fn run_pending() -> usize {
    let mut ran = 0;
    while SYSTEM_QUEUE.run_one() {
        ran += 1;
    }
    ran
}
