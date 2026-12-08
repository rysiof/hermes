//! A work queue's configuration: `no_yield`, and with `WORKQUEUE_WORK_TIMEOUT` a limit on how long an item
//! may run, past which it's reported and the queue's thread is ended. The queues are above main, so they've
//! done what they can by the time main goes on.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::thread::{sched_lock, sched_unlock, sleep};
use hermes::time::{millis_to_ticks, now};
use hermes::workq::{Work, WorkQueueConfig};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 768 } else { 4096 };

static ORDER: AtomicU32 = AtomicU32::new(0);

fn append(digit: u32) {
    ORDER.store(ORDER.load(SeqCst) * 10 + digit, SeqCst);
}

fn take_order() -> u32 {
    let order = ORDER.load(SeqCst);
    ORDER.store(0, SeqCst);
    order
}

hermes::workqueue!(YIELDING, stack = THREAD_STACK, priority = 10);
hermes::workqueue!(
    STRAIGHT,
    stack = THREAD_STACK,
    priority = 10,
    config = WorkQueueConfig {
        no_yield: true,
        ..WorkQueueConfig::DEFAULT
    }
);
hermes::workqueue!(
    WATCHED,
    stack = THREAD_STACK,
    priority = 10,
    config = WorkQueueConfig {
        work_timeout_ms: 50,
        ..WorkQueueConfig::DEFAULT
    }
);

static ONE: Work = Work::new(|| append(1));
static TWO: Work = Work::new(|| append(2));
static THREE: Work = Work::new(|| append(3));

fn other() {
    append(9);
}

hermes::thread!(OTHER, stack = THREAD_STACK, priority = 10, other);

/// Starts each queue the first time a case needs it, as cases come in any order.
fn start(queue: &'static hermes::workq::WorkQueue, started: &AtomicBool) {
    if !started.load(SeqCst) {
        started.store(true, SeqCst);
        queue.start();
    }
}

/// Three items for `queue` and a thread of its priority all ready at once, then let go.
fn three_and_another(queue: &'static hermes::workq::WorkQueue) -> u32 {
    take_order();
    sched_lock();
    ONE.submit_to(queue);
    TWO.submit_to(queue);
    THREE.submit_to(queue);
    OTHER.start();
    sched_unlock();
    OTHER.join();
    while ONE.is_pending() || TWO.is_pending() || THREE.is_pending() {
        sleep(1);
    }
    take_order()
}

static SLOW_DONE: AtomicBool = AtomicBool::new(false);
static QUICK_DONE: AtomicBool = AtomicBool::new(false);
static AFTER_DONE: AtomicBool = AtomicBool::new(false);

static RELEASE: AtomicBool = AtomicBool::new(false);

/// Never finishes by itself, and never reads the clock: QEMU's nRF51 timer, on `qemu_cortex_m0`, never
/// reaches its compare while it's read all the time. The queue's thread is above main, so main only gets
/// back if it's ended, and if it isn't, the run times out.
fn slow() {
    while !RELEASE.load(SeqCst) {
        core::hint::spin_loop();
    }
    SLOW_DONE.store(true, SeqCst);
}

static SLOW: Work = Work::new(slow);
static QUICK: Work = Work::new(|| {
    let until = now() + millis_to_ticks(5);
    while now() < until {
        core::hint::spin_loop();
    }
    QUICK_DONE.store(true, SeqCst);
});
static AFTER: Work = Work::new(|| AFTER_DONE.store(true, SeqCst));

/// The thread a `workqueue!` runs on, found as the one that ran an item on it.
static WATCHED_THREAD: AtomicU32 = AtomicU32::new(u32::MAX);
static WHO: Work = Work::new(|| WATCHED_THREAD.store(u32::from(hermes::thread::current().0), SeqCst));

hermes::ktest! {
    fn a_queue_yields_to_its_equals_between_items() {
        static S: AtomicBool = AtomicBool::new(false);
        start(&YIELDING, &S);
        assert_eq!(three_and_another(&YIELDING), 1923);
    }

    fn a_queue_told_not_to_yield_runs_all_it_has_first() {
        static S: AtomicBool = AtomicBool::new(false);
        start(&STRAIGHT, &S);
        assert_eq!(three_and_another(&STRAIGHT), 1239);
    }

    fn an_item_running_too_long_ends_its_queue_and_is_reported() {
        static S: AtomicBool = AtomicBool::new(false);
        start(&WATCHED, &S);
        WHO.submit_to(&WATCHED);
        while WHO.is_pending() {
            sleep(1);
        }
        // In time, nothing happens.
        QUICK.submit_to(&WATCHED);
        while !QUICK_DONE.load(SeqCst) {
            sleep(1);
        }
        assert!(WATCHED.overran().is_none());
        let start = now();
        SLOW.submit_to(&WATCHED);
        AFTER.submit_to(&WATCHED);
        // The queue's thread is above main: main gets back once it's ended.
        let back = now() - start;
        assert!(back >= millis_to_ticks(50), "back after {back} ticks, before the limit");
        assert!(!SLOW_DONE.load(SeqCst), "the slow item was let finish");
        assert!(WATCHED.overran().is_some_and(|handler| core::ptr::fn_addr_eq(handler, slow as fn())));
        // Were it still there, this would let it finish, and the next item run.
        RELEASE.store(true, SeqCst);
        sleep(100);
        assert!(!SLOW_DONE.load(SeqCst) && !AFTER_DONE.load(SeqCst), "the queue went on");
        // What was queued behind it stays queued, as in Zephyr.
        assert!(AFTER.is_pending());
        let id = WATCHED_THREAD.load(SeqCst) as usize;
        let info = hermes::thread::info(id).expect("its slot");
        assert_eq!(info.status, hermes::thread::ThreadStatus::Exited);
    }
}

hermes::ktest_main!("workq_timeout");
