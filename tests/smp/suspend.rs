//! Suspending a thread that's running right now on another CPU, which only an interrupt can reach. Once
//! `suspend` has returned, it isn't running any more, whatever it was doing.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::smp::cpu_bit;
use hermes::thread::{ThreadStatus, info, set_current_cpu_mask};
use hermes::time::{millis_to_ticks, now};

static COUNT: AtomicU32 = AtomicU32::new(0);
static STOP: AtomicBool = AtomicBool::new(false);

fn count() {
    while !STOP.load(SeqCst) {
        COUNT.fetch_add(1, SeqCst);
    }
}

hermes::thread!(SPINNER, stack = 8192, priority = 20, count);

fn wait_for_a_count_above(value: u32) {
    let give_up = now() + millis_to_ticks(30_000);
    while COUNT.load(SeqCst) <= value {
        assert!(now() < give_up, "it isn't running");
        core::hint::spin_loop();
    }
}

hermes::ktest! {
    fn a_thread_running_on_another_cpu_stops_before_suspend_returns() {
        set_current_cpu_mask(cpu_bit(0));
        SPINNER.set_cpu_mask(cpu_bit(1));
        SPINNER.start();
        for _ in 0..20 {
            wait_for_a_count_above(COUNT.load(SeqCst));
            SPINNER.suspend();
            let stopped_at = COUNT.load(SeqCst);
            let id = SPINNER.id().unwrap().index();
            assert!(matches!(info(id).unwrap().status, ThreadStatus::Suspended));
            // Long enough for it to have got a good way, were it still going.
            let until = now() + 2;
            while now() < until {
                core::hint::spin_loop();
            }
            assert_eq!(COUNT.load(SeqCst), stopped_at, "it went on after suspend returned");
            SPINNER.resume();
        }
        wait_for_a_count_above(COUNT.load(SeqCst));
        STOP.store(true, SeqCst);
        SPINNER.join();
    }
}

hermes::ktest_main!("smp_suspend");
