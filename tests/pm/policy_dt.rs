//! The same board, with `power-states` changed by an overlay, chooses accordingly.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU8, Ordering::SeqCst};
use hermes::pm::SystemState::{self, *};
use hermes::pm::policy;
use hermes::pm::system::{self, Change, Phase};
use hermes::time::sleep;

static FIRST: AtomicU8 = AtomicU8::new(u8::MAX);

fn first_state(change: Change) {
    if change.phase == Phase::Entering {
        let _ = FIRST.compare_exchange(u8::MAX, change.state as u8, SeqCst, SeqCst);
    }
}

fn state_for_sleep(ms: u64) -> SystemState {
    FIRST.store(u8::MAX, SeqCst);
    system::on_change(first_state).unwrap();
    sleep(ms);
    system::remove_on_change(first_state);
    SystemState::from_raw(FIRST.load(SeqCst))
}

hermes::ktest! {
    fn the_table_is_what_the_overlay_made_it() {
        let states = policy::states();
        assert_eq!(states.len(), 4);
        assert!(!states.iter().any(|s| s.state == SuspendToRam));
        assert_eq!(states.iter().find(|s| s.state == Standby).unwrap().min_residency_us, 1_000_000);
        assert_eq!(states.iter().find(|s| s.state == SuspendToIdle).unwrap().exit_latency_us, 90_000);
    }

    fn exit_latency_counts() {
        // Over the 10 ms minimum residency, but not with 90 ms to come back on top.
        assert_eq!(state_for_sleep(60), RuntimeIdle);
        assert_eq!(state_for_sleep(150), SuspendToIdle);
    }

    fn min_residency_counts() {
        // On a normal board's numbers this would have been standby.
        assert_eq!(state_for_sleep(300), SuspendToIdle);
    }

    fn a_disabled_state_isnt_used() {
        assert_eq!(state_for_sleep(1100), Standby);
    }
}

hermes::ktest_main!("pm_policy_dt");
