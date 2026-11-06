//! A thread running into the bottom of its stack is stopped as it gets there, by the memory protection's
//! stack guard: the MPU on Armv7-M, PMP on RISC-V in machine mode. Built without HW_STACK_PROTECTION,
//! the same thread gets all the way to the canary, comes back, and STACK_SENTINEL finds it out at its
//! next switch, which is the difference the two tests of this look for.
//! verifies: HRM-STACK-002
#![no_std]
#![no_main]

use core::hint::black_box;
use hermes::thread::{current, sleep, stack_info};

/// How far above the bottom the calls stop, which leaves the guard, with what aligning it leaves
/// below, and an interrupt's frame stacked from here, well clear of it.
const STOP_ABOVE: usize = 1024;

/// Keeps 64 bytes on the stack per call, down to `STOP_ABOVE` from the bottom, and from there writes
/// on down, a word at a time, as calls further would, as far as the bottom, where the canary is.
#[inline(never)]
fn descend(bottom: usize) -> u32 {
    let room = black_box([0x5a5a_5a5a_u32; 16]);
    let here = (&raw const room) as usize;
    if here > bottom + STOP_ABOVE {
        return descend(bottom).wrapping_add(black_box(room)[0]);
    }
    let mut at = here & !3;
    while at > bottom {
        at -= 4;
        // SAFETY: below this frame, in this thread's own stack, which nothing else is using: the
        // frames an interrupt might stack there are gone by the time it's back.
        unsafe { (at as *mut u32).write_volatile(0xdead_beef) };
    }
    0
}

fn overflows() {
    let bottom = stack_info(current()).expect("a thread knows its stack").start;
    black_box(descend(bottom));
    hermes::println!("back from the bottom of the stack");
    // A switch, at which STACK_SENTINEL looks at the canary.
    sleep(1);
}

hermes::thread!(OVERFLOWS, stack = 4096, priority = 5, overflows);

hermes::ktest! {
    fn breaks_the_rule() {
        OVERFLOWS.start();
        OVERFLOWS.join();
        // Only gets here if the thread was somehow allowed to end.
    }
}

hermes::ktest_main!("stack_guard");
