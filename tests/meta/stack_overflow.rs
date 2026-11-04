//! Damaging the bottom of a stack must be caught by the sentinel at the next switch.
#![no_std]
#![no_main]

use hermes::thread::{Stack, Thread, yield_now};

static STACK: Stack<1024> = Stack::new();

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
