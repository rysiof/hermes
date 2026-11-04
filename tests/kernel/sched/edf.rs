//! Earliest deadline first: deadlines order threads within a priority, and only there.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::thread::{self, set_deadline};

// Thumb-1 is dense, and a Cortex-M0 has 16 KiB of RAM for all of this.
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 640 } else { 2048 };

static ORDER: AtomicU32 = AtomicU32::new(0);

fn append(digit: u32) {
    ORDER.store(ORDER.load(SeqCst) * 10 + digit, SeqCst);
}

fn one() {
    append(1);
}

fn two() {
    append(2);
}

fn three() {
    append(3);
}

hermes::thread!(ONE, stack = THREAD_STACK, priority = 5, one);
hermes::thread!(TWO, stack = THREAD_STACK, priority = 5, two);
hermes::thread!(THREE, stack = THREAD_STACK, priority = 5, three);
hermes::thread!(URGENT, stack = THREAD_STACK, priority = 4, three);

fn runs_after_lowering_itself() {
    append(1);
    // Later than the waiting thread's deadline, so it should run first.
    set_deadline(200);
    append(3);
}

fn waiting() {
    append(2);
}

hermes::thread!(LOWERS, stack = THREAD_STACK, priority = 5, runs_after_lowering_itself);
hermes::thread!(WAITING, stack = THREAD_STACK, priority = 5, waiting);

hermes::ktest! {
    // verifies: HRM-SCHED-005
    fn earliest_deadline_runs_first_whatever_the_start_order() {
        ORDER.store(0, SeqCst);
        thread::sched_lock();
        THREE.start_with_deadline(Some(300));
        ONE.start_with_deadline(Some(100));
        TWO.start_with_deadline(Some(200));
        thread::sched_unlock();
        assert_eq!(ORDER.load(SeqCst), 123);
    }

    // verifies: HRM-SCHED-005
    fn priority_outranks_any_deadline() {
        ORDER.store(0, SeqCst);
        thread::sched_lock();
        ONE.start_with_deadline(Some(1));
        URGENT.start_with_deadline(Some(1_000_000));
        thread::sched_unlock();
        assert_eq!(ORDER.load(SeqCst), 31);
    }

    // verifies: HRM-SCHED-005
    fn no_deadline_runs_after_any_deadline() {
        ORDER.store(0, SeqCst);
        thread::sched_lock();
        TWO.start();
        ONE.start_with_deadline(Some(1_000_000));
        thread::sched_unlock();
        assert_eq!(ORDER.load(SeqCst), 12);
    }

    // verifies: HRM-SCHED-005
    fn moving_a_deadline_later_gives_way() {
        ORDER.store(0, SeqCst);
        thread::sched_lock();
        LOWERS.start_with_deadline(Some(100));
        WAITING.start_with_deadline(Some(150));
        thread::sched_unlock();
        assert_eq!(ORDER.load(SeqCst), 123);
    }
}

hermes::ktest_main!("sched_edf");
