//! Cooperative priorities under the preemptive scheduler.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::thread::{sleep, yield_now};
use hermes::time::{millis_to_ticks, now};

static ORDER: AtomicU32 = AtomicU32::new(0);

fn append(digit: u32) {
    ORDER.store(ORDER.load(SeqCst) * 10 + digit, SeqCst);
}

fn urgent() {
    append(2);
}

// Both priorities are in the cooperative band, with URGENT the better of the two.
hermes::thread!(URGENT, stack = 2048, priority = 1, urgent);

fn cooperative_starter() {
    append(1);
    URGENT.start();
    // Better priority, but this thread can't be preempted.
    let start = now();
    while now() - start < millis_to_ticks(5) {}
    append(3);
}

hermes::thread!(COOP, stack = 2048, priority = 3, cooperative_starter);

fn polite() {
    append(1);
    URGENT.start();
    yield_now();
    append(3);
}

hermes::thread!(POLITE, stack = 2048, priority = 3, polite);

hermes::ktest! {
    fn a_cooperative_thread_isnt_preempted_by_a_better_one() {
        ORDER.store(0, SeqCst);
        COOP.start();
        COOP.join();
        URGENT.join();
        assert_eq!(ORDER.load(SeqCst), 132);
    }

    fn a_yield_is_when_it_gives_way() {
        ORDER.store(0, SeqCst);
        POLITE.start();
        POLITE.join();
        URGENT.join();
        assert_eq!(ORDER.load(SeqCst), 123);
    }

    fn main_is_preemptible_so_it_loses_the_cpu_at_once() {
        ORDER.store(0, SeqCst);
        URGENT.start();
        assert_eq!(ORDER.load(SeqCst), 2);
        sleep(1);
    }
}

hermes::ktest_main!("sched_cooperative");
