//! `CONFIG_TIMESLICE_PRIORITY` alone: threads more urgent than it keep the CPU, and others take turns.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::time::{millis_to_ticks, now};

workers!(U1 5, U2 5, L1 20, L2 20);

const TICKS: u64 = hermes_config::TIMESLICE_TICKS as u64;

static RAN: AtomicBool = AtomicBool::new(false);

hermes::ktest! {
    fn more_urgent_than_the_ceiling_is_not_sliced() {
        RAN.store(false, SeqCst);
        U1.run(|| {
            U2.run(|| RAN.store(true, SeqCst));
            let start = now();
            while now() - start < TICKS * 8 {
                core::hint::spin_loop();
            }
            assert!(!RAN.load(SeqCst), "it was sliced, above the ceiling");
        });
        U1.join();
        U2.join();
        assert!(RAN.load(SeqCst));
    }

    fn from_the_ceiling_down_they_take_turns() {
        RAN.store(false, SeqCst);
        L1.run(|| {
            L2.run(|| RAN.store(true, SeqCst));
            let give_up = now() + millis_to_ticks(30_000);
            while !RAN.load(SeqCst) {
                assert!(now() < give_up, "never gave way");
            }
        });
        L1.join();
        L2.join();
    }
}

hermes::ktest_main!("slice_ceiling");
