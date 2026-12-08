//! Meta-IRQ threads, `NUM_METAIRQ_PRIORITIES`: priorities 0 and 1 here, inside the cooperative band of 0 to
//! 3. Everything runs above main, so by the time main goes on it's happened, in an order that's certain on
//! one CPU however the host is loaded.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::irq;
use hermes::sync::Semaphore;
use hermes::thread::{Thread, sched_lock, sched_unlock};
use hermes::time::{Timeout, millis_to_ticks, now};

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

/// A thread that runs whatever it's given.
struct Worker {
    thread: &'static Thread,
    job: &'static AtomicUsize,
}

impl Worker {
    fn run(&self, job: fn()) {
        self.job.store(job as usize, SeqCst);
        self.thread.start();
    }

    fn join(&self) {
        self.thread.join();
    }
}

macro_rules! workers {
    ($($name:ident $priority:literal),+ $(,)?) => { $(
        #[allow(non_snake_case)]
        mod $name {
            use super::*;
            pub static JOB: AtomicUsize = AtomicUsize::new(0);
            fn entry() {
                // SAFETY: `Worker::run` put a `fn()` there.
                let job: fn() = unsafe { core::mem::transmute(JOB.load(SeqCst)) };
                job();
            }
            hermes::thread!(THREAD, stack = THREAD_STACK, priority = $priority, entry);
            pub static WORKER: Worker = Worker { thread: &THREAD, job: &JOB };
        }
        use $name::WORKER as $name;
    )+ };
}

// Two meta-IRQ priorities, a cooperative one that isn't, another below it, and a preemptible one.
workers!(META0 0, META1 1, COOP2 2, COOP3 3, PREEMPT 10, OTHER 10);

static WAKE: Semaphore = Semaphore::new(0, 1);

/// Starts a meta-IRQ at priority 1 that waits for `WAKE`, then does `then`. It's above main, so it's waiting
/// by the time this returns.
fn meta_waits_then(then: fn()) {
    static THEN: AtomicUsize = AtomicUsize::new(0);
    THEN.store(then as usize, SeqCst);
    META1.run(|| {
        WAKE.take(Timeout::Forever).unwrap();
        // SAFETY: `meta_waits_then` put a `fn()` there.
        let then: fn() = unsafe { core::mem::transmute(THEN.load(SeqCst)) };
        then();
    });
}

hermes::ktest! {
    // verifies: HRM-SCHED-010
    fn a_meta_irq_takes_the_cpu_from_a_cooperative_thread() {
        take_order();
        meta_waits_then(|| append(2));
        COOP3.run(|| {
            append(1);
            WAKE.give();
            append(3);
        });
        COOP3.join();
        META1.join();
        assert_eq!(take_order(), 123, "it waited for the cooperative thread");
    }

    // verifies: HRM-SCHED-010
    fn the_cpu_goes_back_to_that_thread_before_anything_more_urgent() {
        take_order();
        meta_waits_then(|| {
            append(2);
            // More urgent than the thread it took the CPU from, but not a meta-IRQ.
            COOP2.run(|| append(5));
            append(3);
        });
        COOP3.run(|| {
            append(1);
            WAKE.give();
            append(4);
        });
        COOP3.join();
        COOP2.join();
        META1.join();
        assert_eq!(take_order(), 12345, "the more urgent thread got there first");
    }

    // verifies: HRM-SCHED-010
    fn a_meta_irq_takes_the_cpu_from_under_the_scheduler_lock() {
        take_order();
        meta_waits_then(|| append(2));
        PREEMPT.run(|| {
            sched_lock();
            append(1);
            WAKE.give();
            append(3);
            sched_unlock();
        });
        PREEMPT.join();
        META1.join();
        assert_eq!(take_order(), 123);
    }

    // verifies: HRM-SCHED-010
    fn a_more_urgent_meta_irq_takes_the_cpu_from_a_less_urgent_one() {
        take_order();
        META1.run(|| {
            append(1);
            META0.run(|| append(2));
            append(3);
        });
        META1.join();
        META0.join();
        assert_eq!(take_order(), 123);
    }

    // verifies: HRM-SCHED-010
    fn a_meta_irq_woken_by_an_interrupt_runs_as_it_returns() {
        static DONE: AtomicBool = AtomicBool::new(false);
        DONE.store(false, SeqCst);
        meta_waits_then(|| DONE.store(true, SeqCst));
        COOP3.run(|| {
            irq::connect(irq::SOFT_LINE, 1, || WAKE.give()).unwrap();
            irq::raise_soft();
            // A cooperative thread that never gives up its CPU: only a meta-IRQ gets in.
            let give_up = now() + millis_to_ticks(200);
            while !DONE.load(SeqCst) && now() < give_up {
                core::hint::spin_loop();
            }
            irq::disconnect(irq::SOFT_LINE);
        });
        COOP3.join();
        META1.join();
        assert!(DONE.load(SeqCst), "the cooperative thread kept its CPU");
    }

    // verifies: HRM-SCHED-010
    fn a_thread_suspended_meanwhile_isnt_gone_back_to() {
        take_order();
        meta_waits_then(|| {
            append(2);
            COOP3.thread.suspend();
            COOP2.run(|| append(3));
        });
        COOP3.run(|| {
            append(1);
            WAKE.give();
            append(4);
        });
        // Back here, the suspended one hasn't finished.
        COOP2.join();
        META1.join();
        assert_eq!(ORDER.load(SeqCst), 123);
        COOP3.thread.resume();
        COOP3.join();
        assert_eq!(take_order(), 1234);
    }

    // verifies: HRM-SCHED-010
    fn being_suspended_ends_what_it_was_owed_even_once_resumed() {
        take_order();
        meta_waits_then(|| {
            append(2);
            COOP3.thread.suspend();
            COOP3.thread.resume();
            // As Zephyr's halt does: it's an ordinary ready thread again, and the more urgent one goes first.
            COOP2.run(|| append(3));
        });
        COOP3.run(|| {
            append(1);
            WAKE.give();
            append(4);
        });
        COOP3.join();
        COOP2.join();
        META1.join();
        assert_eq!(take_order(), 1234);
    }

    // verifies: HRM-SCHED-010
    fn a_thread_owed_a_return_is_owed_it_at_its_new_priority_too() {
        take_order();
        meta_waits_then(|| {
            append(2);
            // Preemptible now, but still owed its CPU before the more urgent one.
            COOP3.thread.set_priority(12);
            COOP2.run(|| append(5));
            append(3);
        });
        COOP3.run(|| {
            use hermes::{Arch, Cpu};
            // Preemptible once given back its CPU, so a tick there would rightly hand it to the more urgent
            // thread before it could say it got it: masked, it says so first. A switch keeps each thread's mask.
            let key = Cpu::irq_lock();
            append(1);
            WAKE.give();
            append(4);
            Cpu::irq_unlock(key);
        });
        COOP3.join();
        COOP2.join();
        META1.join();
        assert_eq!(take_order(), 12345);
    }

    // verifies: HRM-SCHED-006
    fn a_locked_thread_suspended_by_a_meta_irq_takes_its_lock_with_it() {
        take_order();
        meta_waits_then(|| {
            append(2);
            PREEMPT.thread.suspend();
        });
        PREEMPT.run(|| {
            sched_lock();
            append(1);
            WAKE.give();
            append(4);
            sched_unlock();
        });
        META1.join();
        // The CPU isn't locked: a more urgent thread than main takes it at once.
        OTHER.run(|| append(3));
        assert_eq!(ORDER.load(SeqCst), 123, "the suspended thread's lock stayed on the CPU");
        PREEMPT.thread.resume();
        PREEMPT.join();
        OTHER.join();
        assert_eq!(take_order(), 1234);
    }
}

// Ending a thread from another is only with SMP, here with one CPU.
#[cfg(CONFIG_SMP)]
hermes::ktest! {
    // verifies: HRM-SCHED-010
    fn a_thread_owed_a_return_and_aborted_is_owed_nothing() {
        take_order();
        meta_waits_then(|| {
            append(2);
            COOP3.thread.abort();
            COOP2.run(|| append(3));
        });
        COOP3.run(|| {
            append(1);
            WAKE.give();
            append(9);
        });
        COOP2.join();
        META1.join();
        assert_eq!(take_order(), 123);
    }

    // verifies: HRM-SCHED-006
    fn a_locked_thread_aborted_by_a_meta_irq_leaves_no_lock_behind() {
        take_order();
        meta_waits_then(|| {
            append(2);
            PREEMPT.thread.abort();
        });
        PREEMPT.run(|| {
            sched_lock();
            append(1);
            WAKE.give();
            append(9);
            sched_unlock();
        });
        META1.join();
        OTHER.run(|| append(3));
        assert_eq!(ORDER.load(SeqCst), 123, "the ended thread's lock stayed on the CPU");
        OTHER.join();
        assert_eq!(take_order(), 123);
    }
}

hermes::ktest_main!("sched_metairq");
