//! A thread running off its stack on Armv8-M is stopped there and then, by the stack limit register.
//! verifies: HRM-STACK-002
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

static DEEPEST: AtomicU32 = AtomicU32::new(0);

/// Keeps a kilobyte on the stack per call, and doesn't let the compiler think better of it.
#[inline(never)]
#[allow(unconditional_recursion)]
fn recurse(depth: u32) -> u32 {
    let room = core::hint::black_box([depth; 256]);
    DEEPEST.store(depth, SeqCst);
    let below = recurse(depth + 1);
    core::hint::black_box(room)[0].wrapping_add(below)
}

fn overflows() {
    hermes::println!("{}", recurse(0));
}

hermes::thread!(OVERFLOWS, stack = 4096, priority = 5, overflows);

hermes::ktest! {
    fn breaks_the_rule() {
        OVERFLOWS.start();
        OVERFLOWS.join();
        // Only gets here if the thread was somehow allowed to end.
    }
}

hermes::ktest_main!("stack_limit");
