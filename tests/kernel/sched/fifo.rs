//! The cooperative scheduler: nothing takes the CPU until the running thread gives it up.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::thread::{sleep, yield_now};

static ORDER: AtomicU32 = AtomicU32::new(0);

fn append(digit: u32) {
    ORDER.store(ORDER.load(SeqCst) * 10 + digit, SeqCst);
}

fn first() {
    append(1);
}

fn second() {
    append(2);
}

// Priorities are deliberately backwards, to show they don't matter here.
hermes::thread!(FIRST, stack = 2048, priority = 10, first);
hermes::thread!(SECOND, stack = 2048, priority = 1, second);

fn spin_a_while() {
    let start = hermes::time::now();
    while hermes::time::now() - start < hermes::time::millis_to_ticks(30) {}
    append(1);
}

hermes::thread!(HOG, stack = 2048, priority = 1, spin_a_while);

hermes::ktest! {
    fn start_doesnt_preempt_even_at_a_better_priority() {
        ORDER.store(0, SeqCst);
        FIRST.start();
        SECOND.start();
        assert_eq!(ORDER.load(SeqCst), 0);
        FIRST.join();
        SECOND.join();
    }

    fn threads_run_in_the_order_they_became_runnable() {
        ORDER.store(0, SeqCst);
        SECOND.start();
        FIRST.start();
        yield_now();
        assert_eq!(ORDER.load(SeqCst), 21);
    }

    fn a_running_thread_keeps_the_cpu_through_timer_interrupts() {
        ORDER.store(0, SeqCst);
        HOG.start();
        // Sleeping hands over the CPU. If the hog were preempted, main would come back
        // first; it can't, because the hog never gives way until it's done.
        sleep(1);
        assert_eq!(ORDER.load(SeqCst), 1);
    }
}

hermes::ktest_main!("sched_fifo");
