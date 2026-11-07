//! Damaging the bottom of a stack must be caught by the sentinel at the next switch.
#![no_std]
#![no_main]

use hermes::thread::{Stack, Thread, yield_now};

// The sentinel's panic runs on this stack, as the switch that finds the canary gone does: on RV64, formatting
// its message goes 1376 bytes down. At 1 KiB that ran off the bottom, over .data, with no guard, and into the
// guard with HW_STACK_PROTECTION, which sits just above the canary: the run ended "fatal CPU exception" with the
// message lost. 2 KiB holds it, with the guard and what aligning it costs below.
static STACK: Stack<2048> = Stack::new();

fn region() -> (*mut u8, usize) {
    STACK.region()
}

fn overruns_its_stack() {
    // The address comes from the stack itself. Searching for the canary's value wouldn't
    // be reliable: an interrupt can push a register holding a copy of it.
    // SAFETY: not safe at all, deliberately. This is the word an overflow would hit.
    unsafe { region().0.cast::<usize>().write_volatile(0) };
    yield_now();
}

static OVERRUN: Thread = Thread::new(overruns_its_stack, region, 16);

hermes::ktest! {
    // verifies: HRM-STACK-001
    fn overflow_is_detected() {
        OVERRUN.start();
        OVERRUN.join();
    }
}

hermes::ktest_main!("meta");
