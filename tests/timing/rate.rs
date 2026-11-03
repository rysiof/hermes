//! The kernel's clock goes at the right rate, by a clock that isn't it: the board's RTC. Every other
//! test measures time with the clock it's testing, so a counter whose rate is wrong, such as the TSC
//! measured wrongly against the LAPIC, would pass them all.
#![no_std]
#![no_main]

use hermes::rtc::{self, Rtc};
use hermes::{println, time};

const SECONDS: u64 = 3;

fn clock() -> &'static dyn Rtc {
    rtc::get("rtc0").expect("the board's clock should be there, and started")
}

fn rtc_seconds() -> u64 {
    clock().get_time().unwrap().to_unix().unwrap()
}

/// Spins until the RTC's second changes, and says when that was by the kernel's clock.
fn next_second_edge() -> (u64, u64) {
    let start = rtc_seconds();
    let deadline = time::uptime_millis() + 20_000;
    loop {
        let now = rtc_seconds();
        if now != start {
            return (now, time::uptime_micros());
        }
        assert!(time::uptime_millis() < deadline, "the RTC doesn't move");
    }
}

hermes::ktest! {
    fn the_kernel_clock_keeps_time_with_the_rtc() {
        let (first, start) = next_second_edge();
        let mut last = (first, start);
        while last.0 < first + SECONDS {
            last = next_second_edge();
        }
        let micros = last.1 - start;
        let expected = (last.0 - first) * 1_000_000;
        println!("{} RTC seconds took {} us by the kernel's clock", last.0 - first, micros);
        // Generous, as the host can hold either up, but a rate out by a fifth is a bug.
        assert!(micros.abs_diff(expected) <= expected / 5, "{micros} us for {expected}");
    }
}

hermes::ktest_main!("rate");
