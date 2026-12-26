//! Thread lifecycle and scheduling behaviour, on the default scheduler.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::thread::{self, ThreadEnd, current_priority, sleep, yield_now};
use hermes::{Arch, Cpu, irq};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

// Thumb-1 is dense, and a Cortex-M0 has 16 KiB of RAM for all of this.
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 640 } else { 2048 };

static RAN: AtomicBool = AtomicBool::new(false);
static ORDER: AtomicU32 = AtomicU32::new(0);

fn set_ran() {
    RAN.store(true, SeqCst);
}

hermes::thread!(HIGH, stack = THREAD_STACK, priority = 1, set_ran);
hermes::thread!(LOW, stack = THREAD_STACK, priority = 30, set_ran);

fn append(digit: u32) {
    ORDER.store(ORDER.load(SeqCst) * 10 + digit, SeqCst);
}

fn a() {
    append(1);
    yield_now();
    append(3);
}

fn b() {
    append(2);
    yield_now();
    append(4);
}

hermes::thread!(YIELD_A, stack = THREAD_STACK, priority = 5, a);
hermes::thread!(YIELD_B, stack = THREAD_STACK, priority = 5, b);

fn sleeper() {
    sleep(20);
    RAN.store(true, SeqCst);
}

hermes::thread!(SLEEPER, stack = THREAD_STACK, priority = 2, sleeper);

static SPINNING: AtomicU32 = AtomicU32::new(0);
static STOP: AtomicBool = AtomicBool::new(false);

fn spin_a() {
    while !STOP.load(SeqCst) {
        SPINNING.fetch_or(1, SeqCst);
        hermes::time::now();
    }
}

fn spin_b() {
    while !STOP.load(SeqCst) {
        SPINNING.fetch_or(2, SeqCst);
        hermes::time::now();
    }
}

hermes::thread!(SPIN_A, stack = THREAD_STACK, priority = 20, spin_a);
hermes::thread!(SPIN_B, stack = THREAD_STACK, priority = 20, spin_b);

static ENDED_UNDER_IT: AtomicU32 = AtomicU32::new(0);
static TOO_SOON: AtomicU32 = AtomicU32::new(0);

/// Ends with an interrupt waiting to be let in, which on Cortex-M is before the exception that switches.
fn ends_with_an_interrupt_waiting() {
    let _masked = Cpu::irq_lock();
    irq::raise_soft();
    thread::exit(7)
}

hermes::thread!(ENDS, stack = THREAD_STACK, priority = 5, ends_with_an_interrupt_waiting);

fn looks_at_the_ended() {
    ENDED_UNDER_IT.fetch_add(1, SeqCst);
    if ENDS.id() == Some(thread::current()) && (ENDS.end().is_some() || ENDS.is_finished()) {
        TOO_SOON.fetch_add(1, SeqCst);
    }
}

hermes::ktest! {
    // verifies: HRM-SCHED-001
    fn higher_priority_preempts_on_start() {
        RAN.store(false, SeqCst);
        HIGH.start();
        assert!(RAN.load(SeqCst), "should have run before start returned");
        assert!(HIGH.is_finished());
    }

    // verifies: HRM-SCHED-001
    fn lower_priority_waits_for_the_cpu() {
        RAN.store(false, SeqCst);
        LOW.start();
        assert!(!RAN.load(SeqCst), "shouldn't run while main is runnable");
        LOW.join();
        assert!(RAN.load(SeqCst));
    }

    // verifies: HRM-SCHED-002
    fn equal_priorities_alternate_on_yield() {
        ORDER.store(0, SeqCst);
        // Stops them starting until both are queued.
        thread::sched_lock();
        YIELD_A.start();
        YIELD_B.start();
        thread::sched_unlock();
        YIELD_A.join();
        YIELD_B.join();
        assert_eq!(ORDER.load(SeqCst), 1234);
    }

    // verifies: HRM-TIME-002
    fn sleep_lasts_at_least_as_long_as_asked() {
        let before = hermes::time::now();
        sleep(10);
        let elapsed = hermes::time::now() - before;
        assert!(elapsed >= hermes::time::millis_to_ticks(10), "slept {} ticks", elapsed);
        assert!(elapsed < hermes::time::millis_to_ticks(5000), "slept {} ticks", elapsed);
    }

    // verifies: HRM-THREAD-004
    fn sleeping_thread_lets_others_run_then_preempts_them() {
        RAN.store(false, SeqCst);
        let before = hermes::time::now();
        SLEEPER.start();
        let ran = RAN.load(SeqCst);
        // Its 20 ms can only have gone if the host held this up that long, which says nothing.
        if hermes::time::now() - before < hermes::time::millis_to_ticks(20) {
            assert!(!ran, "should be asleep, leaving main running");
        }
        let deadline = hermes::time::now() + hermes::time::millis_to_ticks(5000);
        while !RAN.load(SeqCst) {
            assert!(hermes::time::now() < deadline, "never woke");
        }
    }

    // verifies: HRM-SCHED-004
    fn time_slicing_shares_the_cpu_between_equals() {
        // Below main, so the sleep lets them run. Both must make progress even though
        // neither ever blocks or yields, which takes preemption by the timer.
        SPINNING.store(0, SeqCst);
        STOP.store(false, SeqCst);
        SPIN_A.start();
        SPIN_B.start();
        sleep(100);
        STOP.store(true, SeqCst);
        SPIN_A.join();
        SPIN_B.join();
        assert_eq!(SPINNING.load(SeqCst), 3);
    }

    // verifies: HRM-SCHED-006
    fn sched_lock_defers_preemption() {
        RAN.store(false, SeqCst);
        thread::sched_lock();
        HIGH.start();
        assert!(!RAN.load(SeqCst));
        thread::sched_unlock();
        assert!(RAN.load(SeqCst));
    }

    // verifies: HRM-THREAD-003
    fn a_finished_thread_can_be_started_again() {
        for _ in 0..3 {
            RAN.store(false, SeqCst);
            HIGH.start();
            assert!(RAN.load(SeqCst));
        }
    }

    // verifies: HRM-THREAD-003
    fn main_has_its_configured_priority() {
        assert_eq!(current_priority() as u32, hermes_config::MAIN_THREAD_PRIORITY);
    }

    // verifies: HRM-THREAD-003
    fn an_ended_thread_has_not_finished_in_an_interrupt_before_the_switch() {
        irq::connect(irq::SOFT_LINE, 1, looks_at_the_ended).unwrap();
        ENDS.start();
        ENDS.join();
        // It can be the next thread's first instructions that let it in.
        for _ in 0..100 {
            if ENDED_UNDER_IT.load(SeqCst) > 0 {
                break;
            }
            sleep(1);
        }
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(ENDED_UNDER_IT.load(SeqCst), 1);
        assert_eq!(TOO_SOON.load(SeqCst), 0, "finished, and still on its stack");
        assert_eq!(ENDS.end(), Some(ThreadEnd::Exited(7)));
    }
}

hermes::ktest_main!("threads");
