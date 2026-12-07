//! `EXCEPTION_STACK_TRACE`: a panic three calls down prints a backtrace, which the runner looks up in the
//! image's symbols and finds the three in, innermost first, past the panic machinery of Rust's `core`. Run
//! as a test of the harness: it passes only if the image fails so.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

static DEPTH: AtomicU32 = AtomicU32::new(0);

#[inline(never)]
fn level_three() {
    if DEPTH.fetch_add(1, SeqCst) < 100 {
        panic!("three calls down");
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

hermes::ktest! {
    fn panics_three_calls_down() {
        level_one();
    }
}

hermes::ktest_main!("meta");
