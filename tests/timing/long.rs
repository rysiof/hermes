//! Asleep for longer than any 32-bit counter here takes to wrap: 27 seconds of MIPS's at 160 MHz, 268
//! of the nRF51's at 16 MHz, 429 of Xtensa's, 4,295 of GPTIMER's microseconds. Each driver keeps count
//! of its wraps by an interrupt at least each half of one, so time keeps going forward, and at the
//! rate the RTC-less boards can only show by how it adds up. Run under `-icount` with `sleep=off`,
//! where QEMU skips idle time, so an hour and a half takes seconds.
#![no_std]
#![no_main]

use hermes::thread::sleep;
use hermes::{println, time};

const SECONDS: u64 = 5_000;
const STEP_SECONDS: u64 = 50;

hermes::ktest! {
    // verifies: HRM-TIME-001
    fn time_keeps_going_past_every_counter_wrapping() {
        let start_ticks = time::now();
        let start_cycles = time::cycles();
        let mut last = start_cycles;
        for _ in 0..SECONDS / STEP_SECONDS {
            sleep(STEP_SECONDS * 1000);
            let now = time::cycles();
            assert!(now > last, "went back from {last} to {now}");
            let step = time::cycles_to_micros(now - last);
            // Never short, and late by no more than an idle CPU can be.
            assert!(step >= STEP_SECONDS * 1_000_000 - 1000, "a {STEP_SECONDS} s sleep took {step} us");
            assert!(step <= STEP_SECONDS * 1_000_000 + 1_000_000, "a {STEP_SECONDS} s sleep took {step} us");
            last = now;
        }
        let ticks = time::now() - start_ticks;
        let seconds = time::ticks_to_millis(ticks) / 1000;
        println!("slept {seconds} s, by {} timer interrupts", time::timer_interrupts());
        // Each step can end anywhere in the tick it's due in, so the whole is short by a tick at most.
        assert!(seconds + 1 >= SECONDS, "{seconds} s");
        let micros = time::cycles_to_micros(time::cycles() - start_cycles);
        assert!(micros + 1_000_000 >= SECONDS * 1_000_000, "{micros} us");
    }
}

hermes::ktest_main!("long");
