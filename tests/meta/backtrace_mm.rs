//! `EXCEPTION_STACK_TRACE` on a thread whose stack `hermes::mm` mapped, outside the image's own RAM: the walk
//! goes by the thread's own stack, so its backtrace still names the three calls. Run as a test of the harness.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::mm;
use hermes::thread::Thread;

static DEPTH: AtomicU32 = AtomicU32::new(0);

#[inline(never)]
fn level_three() {
    if DEPTH.fetch_add(1, SeqCst) < 100 {
        panic!("three calls down, on a mapped stack");
    }
}

#[inline(never)]
fn level_two() {
    DEPTH.fetch_add(1, SeqCst);
    level_three();
    DEPTH.fetch_add(1, SeqCst);
}

#[inline(never)]
fn level_one() {
    DEPTH.fetch_add(1, SeqCst);
    level_two();
    DEPTH.fetch_add(1, SeqCst);
}

fn region() -> (*mut u8, usize) {
    mm::map_stack(16384).unwrap()
}

static ON_MAPPED: Thread = Thread::new(level_one, region, 5);

hermes::ktest! {
    fn panics_on_a_mapped_stack() {
        ON_MAPPED.start();
        ON_MAPPED.join();
    }
}

hermes::ktest_main!("meta");
