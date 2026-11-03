//! A work queue with a priority for each item, after Zephyr's `lib/os/p4wq.c`. Work runs on a pool of threads,
//! each of which takes the item's priority while it's on it, so an urgent item doesn't wait behind a
//! long one unless every thread in the pool is busy, and an item is preempted only by what's more urgent.
//! This is what you want when `workq` is too much a single line, and giving each job a thread is too many.
//!
//! Zephyr's can make threads for itself at startup and hold items by a link in each. Here the threads are
//! named in the declaration, so `CONFIG_MAX_THREADS` and memory use can be seen, and the queue is a heap
//! of fixed size, so a submission beyond it is an error rather than a link that can't fail.

use crate::sync::{Semaphore, SpinLock, WaitError};
use crate::thread::{self, Thread};
use crate::time::Timeout;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering::SeqCst};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::min_heap::MinHeap;
use hermes_kcore::{Instant, Priority};

/// What a thread in a pool sits at while there's nothing to do: the first it does on waking is to
/// look at the queue, then it takes on the priority of what it finds.
const IDLE_WORKER_PRIORITY: Priority = 0;

const STATE_IDLE: u8 = 0;
const STATE_QUEUED: u8 = 1;
const STATE_RUNNING: u8 = 2;

/// Why an item wasn't taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum P4Error {
    /// It's in the queue already, or still running.
    Busy,
    /// The queue is full.
    Full,
}

/// An item of work, which can be submitted again once it's finished.
pub struct P4Work {
    handler: fn(),
    state: AtomicU8,
    done: Semaphore,
}

impl P4Work {
    pub const fn new(handler: fn()) -> Self {
        Self {
            handler,
            state: AtomicU8::new(STATE_IDLE),
            done: Semaphore::new(0, 1),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.state.load(SeqCst) == STATE_IDLE
    }

    /// Waits for the run that's in hand to finish, which is at once if there's none.
    pub fn wait(&'static self, timeout: Timeout) -> Result<(), WaitError> {
        if self.is_finished() {
            return Ok(());
        }
        self.done.take(timeout)
    }
}

struct Item {
    priority: Priority,
    deadline: Instant,
    /// Which came first, so that equal ones go in order.
    sequence: u32,
    work: &'static P4Work,
}

impl Item {
    const fn key(&self) -> (Priority, Instant, u32) {
        (self.priority, self.deadline, self.sequence)
    }
}

impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for Item {}

impl PartialOrd for Item {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Item {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

/// A pool of threads and a queue of up to `QUEUE` items. Use `p4wq!` to declare one.
pub struct P4Wq<const QUEUE: usize> {
    queue: SpinLock<MinHeap<Item, QUEUE>>,
    items: Semaphore,
    sequence: AtomicU32,
    workers: &'static [&'static Thread],
}

impl<const QUEUE: usize> P4Wq<QUEUE> {
    pub const fn new(workers: &'static [&'static Thread]) -> Self {
        Self {
            queue: SpinLock::new(MinHeap::new()),
            items: Semaphore::new(0, u32::MAX),
            sequence: AtomicU32::new(0),
            workers,
        }
    }

    /// Starts its threads, which then wait for work.
    pub fn start(&'static self) {
        for worker in self.workers {
            worker.start();
        }
    }

    /// Puts an item in the queue, to be run at this priority. Items are taken most urgent first, then by
    /// the earliest deadline, which earliest-deadline-first scheduling goes by as well, then
    /// the oldest. It's safe from an interrupt handler.
    pub fn submit(
        &'static self,
        work: &'static P4Work,
        priority: Priority,
        deadline: Option<Instant>,
    ) -> Result<(), P4Error> {
        {
            let mut queue = self.queue.lock();
            if queue.is_full() {
                return Err(P4Error::Full);
            }
            work.state
                .compare_exchange(STATE_IDLE, STATE_QUEUED, SeqCst, SeqCst)
                .map_err(|_| P4Error::Busy)?;
            // The finish of an earlier run, that nobody waited for, isn't this one's.
            let _ = work.done.take(Timeout::NoWait);
            let item = Item {
                priority,
                deadline: deadline.unwrap_or(Instant::MAX),
                sequence: self.sequence.fetch_add(1, SeqCst),
                work,
            };
            if queue.push(item).is_err() {
                unreachable!("there was room, and the lock is held");
            }
        }
        self.items.give();
        Ok(())
    }

    /// Takes an item out of the queue, if it's there. Once it's started, it's too late, and this says so.
    pub fn cancel(&'static self, work: &'static P4Work) -> bool {
        let found = self.queue.lock().remove_if(|item| core::ptr::eq(item.work, work));
        if found.is_some() {
            work.state.store(STATE_IDLE, SeqCst);
            work.done.give();
        }
        found.is_some()
    }

    /// What each of its threads runs.
    pub fn run(&'static self) {
        loop {
            thread::set_current_priority(IDLE_WORKER_PRIORITY);
            let _ = self.items.take(Timeout::Forever);
            // There'll be nothing there if it's been cancelled since.
            let Some(item) = self.queue.lock().pop() else {
                continue;
            };
            item.work.state.store(STATE_RUNNING, SeqCst);
            #[cfg(CONFIG_SCHED_EDF)]
            if item.deadline != Instant::MAX {
                thread::set_deadline(item.deadline);
            }
            thread::set_current_priority(item.priority);
            (item.work.handler)();
            item.work.state.store(STATE_IDLE, SeqCst);
            item.work.done.give();
        }
    }
}

/// Declares a pool: `p4wq!(POOL, workers = [W0, W1], stack = 4096, queue = 8);`, with each worker's
/// name becoming a static thread. `POOL.start()` starts them.
#[macro_export]
macro_rules! p4wq {
    ($vis:vis $name:ident, workers = [$($worker:ident),+ $(,)?], stack = $stack:expr, queue = $queue:expr $(,)?) => {
        $vis static $name: $crate::p4wq::P4Wq<{ $queue }> =
            $crate::p4wq::P4Wq::new(&[$(&$worker),+]);
        $(
            $crate::thread!($worker, stack = $stack, priority = 0, $worker::entry);
            #[allow(non_snake_case)]
            mod $worker {
                pub fn entry() {
                    super::$name.run();
                }
            }
        )+
    };
}
