//! `EXCEPTION_STACK_TRACE`: a fatal CPU exception three calls down prints a backtrace, which the runner
//! looks up in the image's symbols and finds the three in, innermost first. Run as a test of the harness:
//! it passes only if the image fails so.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

static DEPTH: AtomicU32 = AtomicU32::new(0);

#[inline(never)]
fn level_three() {
    DEPTH.fetch_add(1, SeqCst);
    // SAFETY: not safe at all, deliberately. It faults and the image ends.
    unsafe {
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        asm!("unimp");
        #[cfg(target_arch = "aarch64")]
        asm!("udf #0");
        #[cfg(target_arch = "x86_64")]
        asm!("ud2");
    }
    DEPTH.fetch_add(1, SeqCst);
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
    fn faults_three_calls_down() {
        level_one();
    }
}

hermes::ktest_main!("meta");
