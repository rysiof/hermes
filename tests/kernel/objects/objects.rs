//! The priority work queue, and what can be done to a thread from outside. Workers above main's
//! priority of 16 run as soon as they're started and until they block, so what's happened by the time
//! main gets back is certain.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::p4wq::{P4Error, P4Work};
use hermes::sync::{Mutex, Semaphore};
use hermes::thread::{self, ThreadStatus, current_priority, sleep};
use hermes::time::{Timeout, millis_to_ticks, now};

const THREAD_STACK: usize = 8192;
static STEP: AtomicU32 = AtomicU32::new(0);
static GOT: AtomicU32 = AtomicU32::new(0);

fn timeout_ms(ms: u64) -> Timeout {
    Timeout::Ticks(millis_to_ticks(ms))
}

// The thread below main's priority so that it only runs if main stops, and above idle so that it runs then.
static COUNTER: AtomicU32 = AtomicU32::new(0);

fn count_forever() {
    loop {
        COUNTER.fetch_add(1, SeqCst);
        sleep(1);
    }
}

hermes::thread!(TICKER, stack = THREAD_STACK, priority = 5, count_forever);

fn nap() {
    sleep(1_000_000);
    STEP.store(10, SeqCst);
}

hermes::thread!(NAPPER, stack = THREAD_STACK, priority = 5, nap);

static GATE: Semaphore = Semaphore::new(0, 1);

fn wait_on_gate() {
    GATE.take(Timeout::Forever).unwrap();
    STEP.store(20, SeqCst);
}

hermes::thread!(GATED, stack = THREAD_STACK, priority = 5, wait_on_gate);

fn suspends_itself() {
    STEP.store(30, SeqCst);
    thread::suspend_current();
    STEP.store(31, SeqCst);
}

hermes::thread!(SELF_SUSPEND, stack = THREAD_STACK, priority = 5, suspends_itself);

hermes::ktest! {
    // verifies: HRM-SCHED-007
    fn a_suspended_thread_stops_until_its_resumed() {
        TICKER.start();
        sleep(10);
        assert!(COUNTER.load(SeqCst) > 0);
        TICKER.suspend();
        // It was asleep when told. Its sleep runs out, and that's when it stops.
        sleep(5);
        let at = COUNTER.load(SeqCst);
        sleep(20);
        assert_eq!(COUNTER.load(SeqCst), at, "still running while suspended");
        assert_eq!(thread::info(TICKER.id().unwrap().index()).unwrap().status, ThreadStatus::Suspended);
        TICKER.resume();
        sleep(20);
        assert!(COUNTER.load(SeqCst) > at, "didn't come back");
        // Asking twice is the same as once, and so is resuming what's not suspended.
        TICKER.resume();
        TICKER.suspend();
        TICKER.suspend();
        sleep(5);
        TICKER.resume();
        let at = COUNTER.load(SeqCst);
        sleep(20);
        assert!(COUNTER.load(SeqCst) > at);
    }

    // verifies: HRM-SCHED-007
    fn a_thread_can_suspend_itself() {
        STEP.store(0, SeqCst);
        SELF_SUSPEND.start();
        assert_eq!(STEP.load(SeqCst), 30);
        assert!(!SELF_SUSPEND.is_finished());
        SELF_SUSPEND.resume();
        SELF_SUSPEND.join();
        assert_eq!(STEP.load(SeqCst), 31);
    }

    // verifies: HRM-SCHED-007
    fn a_thread_suspended_during_a_wait_keeps_what_it_was_given() {
        STEP.store(0, SeqCst);
        GATED.start();
        GATED.suspend();
        assert_eq!(thread::info(GATED.id().unwrap().index()).unwrap().status, ThreadStatus::Blocked);
        GATE.give();
        // The unit is handed to it, and it can't take that any further till it's resumed.
        assert_eq!(GATE.count(), 0);
        sleep(5);
        assert_eq!(STEP.load(SeqCst), 0);
        assert_eq!(thread::info(GATED.id().unwrap().index()).unwrap().status, ThreadStatus::Suspended);
        GATED.resume();
        GATED.join();
        assert_eq!(STEP.load(SeqCst), 20);
    }

    // verifies: HRM-THREAD-004
    fn wakeup_ends_a_sleep_and_nothing_else() {
        STEP.store(0, SeqCst);
        NAPPER.start();
        assert_eq!(STEP.load(SeqCst), 0);
        let before = now();
        NAPPER.wakeup();
        NAPPER.join();
        assert_eq!(STEP.load(SeqCst), 10);
        assert!(now() - before < millis_to_ticks(10_000));
        // One waiting for something goes on waiting.
        STEP.store(0, SeqCst);
        GATED.start();
        GATED.wakeup();
        sleep(5);
        assert_eq!(STEP.load(SeqCst), 0, "woke from a semaphore with nothing given");
        GATE.give();
        GATED.join();
        assert_eq!(STEP.load(SeqCst), 20);
    }
}

static LOCK: Mutex = Mutex::new();

fn hold_lock() {
    LOCK.lock(Timeout::Forever).unwrap();
    GOT.store(u32::from(current_priority()), SeqCst);
    while STEP.load(SeqCst) == 0 {
        sleep(1);
    }
    GOT.store(u32::from(current_priority()), SeqCst);
    LOCK.unlock().unwrap();
    STEP.store(2, SeqCst);
    GOT.store(u32::from(current_priority()), SeqCst);
}

fn want_lock() {
    LOCK.lock(Timeout::Forever).unwrap();
    LOCK.unlock().unwrap();
}

hermes::thread!(HOLDER, stack = THREAD_STACK, priority = 12, hold_lock);
hermes::thread!(WAITER, stack = THREAD_STACK, priority = 3, want_lock);

fn spin_at_priority() {
    GOT.store(u32::from(current_priority()), SeqCst);
    thread::set_current_priority(20);
    // Main at 16 now runs ahead of this.
    GOT.store(u32::from(current_priority()) + 100, SeqCst);
}

hermes::thread!(OWN_PRIORITY, stack = THREAD_STACK, priority = 5, spin_at_priority);

hermes::ktest! {
    // verifies: HRM-SCHED-008
    fn priority_can_be_changed_and_order_goes_by_it() {
        GOT.store(0, SeqCst);
        OWN_PRIORITY.start();
        // It lowered itself below main and hasn't got to run again.
        assert_eq!(GOT.load(SeqCst), 5);
        OWN_PRIORITY.set_priority(4);
        // Raised again, it preempted main just then, and finished.
        assert_eq!(GOT.load(SeqCst), 104);
        OWN_PRIORITY.join();
        // Starting over puts back the one it was declared with.
        OWN_PRIORITY.start();
        assert_eq!(GOT.load(SeqCst), 5);
        OWN_PRIORITY.join();
    }

    // verifies: HRM-MUTEX-007
    fn a_change_of_priority_keeps_what_a_mutex_lends() {
        STEP.store(0, SeqCst);
        HOLDER.start();
        sleep(5);
        WAITER.start();
        // The holder inherits 3 from the waiter. Lowering its own priority doesn't take that away.
        HOLDER.set_priority(25);
        assert_eq!(thread::info(HOLDER.id().unwrap().index()).unwrap().priority, 3);
        STEP.store(1, SeqCst);
        HOLDER.join();
        // At the end, with no one to inherit from, it's where it was put.
        assert_eq!(GOT.load(SeqCst), 25);
        WAITER.join();
    }
}

static RUN_ORDER: AtomicU32 = AtomicU32::new(0);
static PRIORITY_SEEN: AtomicU32 = AtomicU32::new(0);
static RELEASE: Semaphore = Semaphore::new(0, 8);

fn append(digit: u32) {
    RUN_ORDER.store(RUN_ORDER.load(SeqCst) * 10 + digit, SeqCst);
}

fn blocker() {
    RELEASE.take(Timeout::Forever).unwrap();
    append(1);
}

fn second_blocker() {
    RELEASE.take(Timeout::Forever).unwrap();
    append(2);
}

fn urgent() {
    PRIORITY_SEEN.store(u32::from(current_priority()), SeqCst);
    append(3);
}

fn medium() {
    append(4);
}

fn background() {
    append(5);
}

hermes::p4wq!(POOL, workers = [P4_A, P4_B], stack = THREAD_STACK, queue = 4);

static BLOCKER: P4Work = P4Work::new(blocker);
static BLOCKER_2: P4Work = P4Work::new(second_blocker);
static URGENT: P4Work = P4Work::new(urgent);
static MEDIUM: P4Work = P4Work::new(medium);
static BACKGROUND: P4Work = P4Work::new(background);

hermes::ktest! {
    fn a_pool_runs_items_at_their_priority_most_urgent_first() {
        POOL.start();
        // Both threads get something that holds them, at above main so they take it at once.
        POOL.submit(&BLOCKER, 10, None).unwrap();
        POOL.submit(&BLOCKER_2, 10, None).unwrap();
        // While they're both busy, these wait, in an order that isn't how they came. The queue has
        // nothing to do with main having lower priority than them.
        POOL.submit(&BACKGROUND, 12, None).unwrap();
        POOL.submit(&MEDIUM, 11, Some(100)).unwrap();
        POOL.submit(&URGENT, 11, Some(50)).unwrap();
        // Being in the queue twice isn't allowed, and neither is running.
        assert_eq!(POOL.submit(&URGENT, 11, None), Err(P4Error::Busy));
        assert_eq!(POOL.submit(&BLOCKER, 11, None), Err(P4Error::Busy));
        assert_eq!(RUN_ORDER.load(SeqCst), 0);
        // Taken back, and the slot freed: it won't run.
        assert!(POOL.cancel(&BACKGROUND));
        assert!(!POOL.cancel(&BACKGROUND));
        assert!(BACKGROUND.is_finished());
        BACKGROUND.wait(Timeout::NoWait).unwrap();
        POOL.submit(&BACKGROUND, 13, None).unwrap();
        // One thread gets free. It's more urgent than main, so it goes straight on through all that's there,
        // most urgent first, before main gets to free the other.
        RELEASE.give();
        RELEASE.give();
        URGENT.wait(timeout_ms(5000)).unwrap();
        MEDIUM.wait(timeout_ms(5000)).unwrap();
        BACKGROUND.wait(timeout_ms(5000)).unwrap();
        assert_eq!(RUN_ORDER.load(SeqCst), 13452, "the wrong order");
        assert_eq!(PRIORITY_SEEN.load(SeqCst), 11, "not at the item's priority");
        BLOCKER.wait(timeout_ms(5000)).unwrap();
        assert!(URGENT.is_finished());
        // And they can go again, with what's been left in `done` not ending the wait early.
        PRIORITY_SEEN.store(0, SeqCst);
        POOL.submit(&URGENT, 9, None).unwrap();
        URGENT.wait(timeout_ms(5000)).unwrap();
        assert_eq!(PRIORITY_SEEN.load(SeqCst), 9);
    }
}

hermes::ktest_main!("objects");
