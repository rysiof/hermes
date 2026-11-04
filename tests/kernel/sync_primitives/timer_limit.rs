//! Timers take up a slot when first started, of which there's a fixed number. Running out has to be
//! an answer, not a problem. This takes all of them, so it's an image of its own.
#![no_std]
#![no_main]

use hermes::sync::{Timer, TimerError};
use hermes::thread::sleep;

static TIMERS: [Timer; 3] = [const { Timer::new(None) }; 3];

hermes::ktest! {
    // verifies: HRM-TIME-005
    fn starting_too_many_timers_is_refused_and_harms_nothing() {
        assert_eq!(TIMERS[0].start(100_000, 0), Ok(()));
        assert_eq!(TIMERS[1].start(100_000, 0), Ok(()));
        assert_eq!(TIMERS[2].start(1, 0), Err(TimerError::NoSlots));
        assert!(!TIMERS[2].is_running());
        TIMERS[0].stop();
        TIMERS[1].stop();
        assert_eq!(TIMERS[2].start(1, 0), Err(TimerError::NoSlots), "the slots stay with their timers");
        assert_eq!(TIMERS[0].start(1, 0), Ok(()), "and they can go on using them");
        sleep(5);
        assert_eq!(TIMERS[0].status(), 1);
    }
}

hermes::ktest_main!("timer_limit");
