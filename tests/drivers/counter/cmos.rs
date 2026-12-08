//! The PC's CMOS clock as a counter of seconds, under QEMU's `mc146818rtc` on `q35`, whose calendar starts at
//! `-rtc base=2024-02-29T23:59:58`: 1709251198 seconds since 1970, as Python's `calendar.timegm` has it, and goes
//! on by the host's clock. QEMU's calendar, not this one, says that two seconds on is the 1st of March.
#![no_std]
#![no_main]

use hermes::counter::{self, Counter, CounterError};

/// `-rtc base`, in seconds since 1970.
const BASE: u64 = 1_709_251_198;

fn cmos() -> &'static dyn Counter {
    counter::get("rtc0").expect("it should have started")
}

/// The count once it's just changed, within ten seconds of the kernel's clock.
fn next_tick() -> u64 {
    let first = cmos().read();
    let deadline = hermes::time::uptime_millis() + 10_000;
    loop {
        let now = cmos().read();
        if now != first {
            return now;
        }
        assert!(hermes::time::uptime_millis() < deadline, "the clock stopped at {first}");
    }
}

hermes::ktest! {
    fn it_counts_seconds_from_qemus_calendar() {
        assert_eq!(cmos().frequency(), 1);
        cmos().start().unwrap();
        let now = cmos().read();
        assert!((BASE..BASE + 30).contains(&now), "{now} isn't 2024-02-29 23:59:58 or just after");
    }

    fn it_goes_on_a_second_at_a_time_across_the_leap_day() {
        let before = next_tick();
        let after = next_tick();
        assert_eq!(after, before + 1);
        // Past 2024-03-01 00:00:00, by QEMU's calendar.
        while cmos().read() < BASE + 2 {
            next_tick();
        }
        assert!(cmos().read() >= 1_709_251_200);
    }

    fn what_it_hasnt_got_is_refused() {
        assert_eq!(cmos().stop(), Err(CounterError::NotSupported));
        assert_eq!(cmos().set_alarm(1, |_| {}, 0), Err(CounterError::NotSupported));
        assert_eq!(cmos().set_top_value(10, None), Err(CounterError::NotSupported));
        assert_eq!(cmos().top_value(), u64::from(u32::MAX));
    }
}

hermes::ktest_main!("counter_cmos");
