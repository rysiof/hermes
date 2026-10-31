//! How busy the CPU looks, for threads that really are busy or asleep. The bounds are wide as a host
//! can stall QEMU, though that time only ever goes to whoever was on the CPU. That's why there are no
//! fine measurements here: `kcore::cpu_load` has those.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::until;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::cpu_load::permille;
use hermes::sync::Timer;
use hermes::thread::sleep;
use hermes::time::{millis_to_ticks, now};

workers!(P20 20);

fn busy_for_ms(ms: u64) {
    let until = now() + millis_to_ticks(ms);
    while now() < until {
        core::hint::spin_loop();
    }
}

hermes::ktest! {
    fn sleeping_is_idle() {
        permille(true);
        sleep(200);
        let load = permille(false);
        assert!(load < 300, "{}", load);
    }
}

hermes::ktest! {
    fn spinning_is_busy() {
        permille(true);
        busy_for_ms(200);
        let load = permille(false);
        assert!(load > 700, "{}", load);
    }
}

hermes::ktest! {
    fn another_threads_work_counts() {
        P20.run(|| busy_for_ms(200));
        permille(true);
        // This thread sleeps: it's the other one that keeps the idle thread out.
        sleep(100);
        let load = permille(false);
        assert!(load > 700, "{}", load);
        until(|| P20.is_finished());
    }
}

hermes::ktest! {
    fn half_busy_shows_as_about_half() {
        permille(true);
        for _ in 0..8 {
            busy_for_ms(25);
            sleep(25);
        }
        let load = permille(false);
        assert!((200..900).contains(&load), "{}", load);
    }
}

hermes::ktest! {
    fn resetting_starts_over_and_not_resetting_doesnt() {
        permille(true);
        busy_for_ms(100);
        let busy = permille(false);
        assert!(busy > 700, "{}", busy);
        sleep(100);
        let so_far = permille(true);
        assert!(so_far < busy && so_far > 200, "{} after {}", so_far, busy);
        sleep(100);
        let after = permille(false);
        assert!(after < 300, "{}", after);
    }
}

hermes::ktest! {
    // The timer's interrupt arrives with idle running, as this thread is asleep, and all of idle's
    // time so far is since the last switch, so it's in no count yet.
    fn a_handler_can_ask_while_idle_is_running() {
        static LOAD: AtomicU32 = AtomicU32::new(u32::MAX);
        fn ask() {
            LOAD.store(permille(false), SeqCst);
        }
        static TIMER: Timer = Timer::new(Some(ask));
        permille(true);
        TIMER.start(150, 0).unwrap();
        // All in one go, or idle would keep being switched away from, which brings its count up to date.
        sleep(400);
        let load = LOAD.load(SeqCst);
        assert_ne!(load, u32::MAX, "the timer hasn't gone off");
        assert!(load < 500, "{}", load);
    }
}

hermes::ktest_main!("cpu_load");
