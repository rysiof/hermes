//! Semaphores and mutexes.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::irq;
use hermes::sync::{Mutex, MutexError, Semaphore, WaitError};
use hermes::thread::{current_priority, sleep};
use hermes::time::Timeout;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

// Thumb-1 is dense, and a Cortex-M0 has 16 KiB of RAM for all of this.
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 640 } else { 2048 };

static SEM: Semaphore = Semaphore::new(0, 3);
static WOKEN: AtomicU32 = AtomicU32::new(0);

fn taker() {
    SEM.take(Timeout::Forever).unwrap();
    WOKEN.fetch_add(1, SeqCst);
}

hermes::thread!(TAKER, stack = THREAD_STACK, priority = 2, taker);

static ORDER: AtomicU32 = AtomicU32::new(0);
static ORDERED_SEM: Semaphore = Semaphore::new(0, 3);

fn ordered(digit: u32) {
    ORDERED_SEM.take(Timeout::Forever).unwrap();
    ORDER.store(ORDER.load(SeqCst) * 10 + digit, SeqCst);
}

fn ordered_low() {
    ordered(3);
}

fn ordered_mid() {
    ordered(2);
}

fn ordered_high() {
    ordered(1);
}

hermes::thread!(ORDERED_LOW, stack = THREAD_STACK, priority = 5, ordered_low);
hermes::thread!(ORDERED_MID, stack = THREAD_STACK, priority = 4, ordered_mid);
hermes::thread!(ORDERED_HIGH, stack = THREAD_STACK, priority = 3, ordered_high);

fn give_from_isr() {
    ISR_SEM.give();
}

static ISR_SEM: Semaphore = Semaphore::new(0, 1);

static MUTEX: Mutex = Mutex::new();
static HOLDER_SAW_PRIORITY: AtomicU32 = AtomicU32::new(0);
static HOLDER_GO: Semaphore = Semaphore::new(0, 1);
static HOLDER_HAS_IT: Semaphore = Semaphore::new(0, 1);
static COUNTER: AtomicU32 = AtomicU32::new(0);

// Starts below main and takes the mutex, then main's high-priority thread contends.
fn holder() {
    MUTEX.lock(Timeout::Forever).unwrap();
    HOLDER_HAS_IT.give();
    HOLDER_GO.take(Timeout::Forever).unwrap();
    HOLDER_SAW_PRIORITY.store(current_priority() as u32, SeqCst);
    MUTEX.unlock().unwrap();
    HOLDER_SAW_PRIORITY.store(
        HOLDER_SAW_PRIORITY.load(SeqCst) * 100 + current_priority() as u32,
        SeqCst,
    );
}

static CONTENDER_GOT_IT: AtomicBool = AtomicBool::new(false);

fn contender() {
    MUTEX.lock(Timeout::Forever).unwrap();
    CONTENDER_GOT_IT.store(true, SeqCst);
    MUTEX.unlock().unwrap();
}

hermes::thread!(HOLDER, stack = THREAD_STACK, priority = 20, holder);
hermes::thread!(CONTENDER, stack = THREAD_STACK, priority = 3, contender);

static SHARED: Mutex = Mutex::new();

fn increments() {
    for _ in 0..200 {
        SHARED.lock(Timeout::Forever).unwrap();
        let value = COUNTER.load(SeqCst);
        // A race here would lose updates if the mutex didn't exclude.
        hermes::thread::yield_now();
        COUNTER.store(value + 1, SeqCst);
        SHARED.unlock().unwrap();
    }
}

hermes::thread!(INC_A, stack = THREAD_STACK, priority = 10, increments);
hermes::thread!(INC_B, stack = THREAD_STACK, priority = 10, increments);

fn not_the_owner() {
    assert_eq!(SHARED.unlock(), Err(MutexError::NotOwner));
    WOKEN.fetch_add(1, SeqCst);
}

hermes::thread!(NOT_OWNER, stack = THREAD_STACK, priority = 2, not_the_owner);

hermes::ktest! {
    // verifies: HRM-SEM-001
    fn take_without_a_unit_fails_or_times_out() {
        assert_eq!(SEM.take(Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_eq!(SEM.take(Timeout::from_millis(5)), Err(WaitError::TimedOut));
    }

    // verifies: HRM-SEM-002
    fn count_respects_the_limit() {
        for _ in 0..5 {
            SEM.give();
        }
        assert_eq!(SEM.count(), 3);
        for _ in 0..3 {
            SEM.take(Timeout::NoWait).unwrap();
        }
        assert_eq!(SEM.count(), 0);
    }

    // verifies: HRM-SEM-003
    fn a_waiter_gets_a_unit_from_give() {
        WOKEN.store(0, SeqCst);
        TAKER.start();
        assert_eq!(WOKEN.load(SeqCst), 0);
        SEM.give();
        assert_eq!(WOKEN.load(SeqCst), 1, "the waiter outranks main, so should already have run");
        assert_eq!(SEM.count(), 0, "the unit went straight to the waiter");
    }

    // verifies: HRM-SEM-003
    fn waiters_wake_most_urgent_first() {
        ORDER.store(0, SeqCst);
        ORDERED_LOW.start();
        ORDERED_HIGH.start();
        ORDERED_MID.start();
        for _ in 0..3 {
            ORDERED_SEM.give();
        }
        assert_eq!(ORDER.load(SeqCst), 123);
    }

    // verifies: HRM-SEM-003
    fn timed_out_waiter_is_removed_from_the_list() {
        assert_eq!(ORDERED_SEM.take(Timeout::from_millis(1)), Err(WaitError::TimedOut));
        // If the timeout had left it queued, this give would wake nobody real.
        ORDERED_SEM.give();
        assert_eq!(ORDERED_SEM.count(), 1);
        ORDERED_SEM.take(Timeout::NoWait).unwrap();
    }

    // verifies: HRM-SEM-004
    fn give_works_from_an_interrupt_handler() {
        irq::connect(irq::SOFT_LINE, 1, give_from_isr).unwrap();
        irq::raise_soft();
        ISR_SEM.take(Timeout::from_millis(1000)).unwrap();
        irq::disconnect(irq::SOFT_LINE);
    }

    // verifies: HRM-MUTEX-002
    fn mutex_is_recursive() {
        MUTEX.lock(Timeout::Forever).unwrap();
        MUTEX.lock(Timeout::Forever).unwrap();
        MUTEX.unlock().unwrap();
        MUTEX.unlock().unwrap();
        assert_eq!(MUTEX.unlock(), Err(MutexError::NotOwner));
    }

    // verifies: HRM-MUTEX-001
    fn mutex_excludes_threads_that_yield_while_holding_it() {
        COUNTER.store(0, SeqCst);
        INC_A.start();
        INC_B.start();
        INC_A.join();
        INC_B.join();
        assert_eq!(COUNTER.load(SeqCst), 400);
    }

    // verifies: HRM-MUTEX-002
    fn only_the_owner_can_unlock() {
        WOKEN.store(0, SeqCst);
        SHARED.lock(Timeout::Forever).unwrap();
        NOT_OWNER.start();
        assert_eq!(WOKEN.load(SeqCst), 1);
        SHARED.unlock().unwrap();
    }

    // verifies: HRM-MUTEX-003
    fn holding_a_mutex_inherits_the_waiters_priority() {
        CONTENDER_GOT_IT.store(false, SeqCst);
        HOLDER.start();
        // Below main, so wait for it to take the mutex: by a signal, not a sleep, which a host that
        // stalls the guest past it would turn into the contender coming first.
        HOLDER_HAS_IT.take(Timeout::from_millis(1000)).unwrap();
        CONTENDER.start();
        assert!(!CONTENDER_GOT_IT.load(SeqCst), "the holder still has it");
        HOLDER_GO.give();
        sleep(5);
        assert!(CONTENDER_GOT_IT.load(SeqCst));
        HOLDER.join();
        // Boosted to the contender's 3 while holding, back to its own 20 after.
        assert_eq!(HOLDER_SAW_PRIORITY.load(SeqCst), 320);
    }
}

hermes::ktest_main!("sync");
