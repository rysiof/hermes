//! Floating point in several threads at once. Each works out a constant its own way, giving up the
//! CPU every so often and being preempted by a thread that does floating point of its own, and each
//! gets exactly the result, to the last bit, that it gets running alone.
//!
//! On a board with floating point registers, that's the kernel keeping them each thread's own across
//! every switch. Elsewhere it's done in software, in ordinary registers, and the same code holds.
//!
//!     bazel run //samples/fpu:fpu_qemu_cortex_m4f
#![no_std]
#![no_main]

use core::hint::black_box;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
// Cortex-M0 and RV32E can't add atomically by themselves, and this does it for them.
use hermes::sync::SpinLock;
use hermes::thread::{sleep, yield_now};
use hermes::{ExitCode, println};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

/// How often a computation gives up the CPU, in steps.
const YIELD_EVERY: u32 = 500;

/// π from Leibniz's series, in double precision.
fn leibniz_pi(terms: u32) -> f64 {
    let mut sum = 0.0f64;
    let mut sign = 1.0f64;
    for k in 0..terms {
        sum += sign / f64::from(2 * k + 1);
        sign = -sign;
        if k.is_multiple_of(YIELD_EVERY) {
            yield_now();
        }
    }
    4.0 * sum
}

/// e as the limit of (1 + 1/n)ⁿ, in double precision.
fn compound_e(n: u32) -> f64 {
    let step = 1.0 + 1.0 / f64::from(n);
    let mut value = 1.0f64;
    for k in 0..n {
        value *= step;
        if k.is_multiple_of(YIELD_EVERY) {
            yield_now();
        }
    }
    value
}

/// π from the Basel problem, Σ 1/k² = π²/6, in single precision, with a square root by Newton.
fn basel_pi(terms: u32) -> f32 {
    let mut sum = 0.0f32;
    for k in 1..=terms {
        let x = k as f32;
        sum += 1.0 / (x * x);
        if k.is_multiple_of(YIELD_EVERY) {
            yield_now();
        }
    }
    let square = 6.0 * sum;
    let mut root = square;
    for _ in 0..20 {
        root = 0.5 * (root + square / root);
    }
    root
}

/// φ as the continued fraction 1 + 1/(1 + 1/(1 + …)), in single precision.
fn golden_ratio(steps: u32) -> f32 {
    let mut x = 1.0f32;
    for k in 0..steps {
        x = 1.0 + 1.0 / x;
        if k.is_multiple_of(YIELD_EVERY) {
            yield_now();
        }
    }
    x
}

const PI_TERMS: u32 = 50_000;
const E_STEPS: u32 = 50_000;
const BASEL_TERMS: u32 = 4_000;
const GOLDEN_STEPS: u32 = 20_000;

/// Each thread's result.
static PI: SpinLock<f64> = SpinLock::new(0.0);
static E: SpinLock<f64> = SpinLock::new(0.0);
static BASEL: SpinLock<f32> = SpinLock::new(0.0);
static GOLDEN: SpinLock<f32> = SpinLock::new(0.0);

fn pi_thread() {
    *PI.lock() = leibniz_pi(black_box(PI_TERMS));
}

fn e_thread() {
    *E.lock() = compound_e(black_box(E_STEPS));
}

fn basel_thread() {
    *BASEL.lock() = basel_pi(black_box(BASEL_TERMS));
}

fn golden_thread() {
    *GOLDEN.lock() = golden_ratio(black_box(GOLDEN_STEPS));
}

// Equal priorities, so they also take turns by time slice, in the middle of a calculation.
hermes::thread!(PI_WORKER, stack = 4096, priority = 10, pi_thread);
hermes::thread!(E_WORKER, stack = 4096, priority = 10, e_thread);
hermes::thread!(BASEL_WORKER, stack = 4096, priority = 10, basel_thread);
hermes::thread!(GOLDEN_WORKER, stack = 4096, priority = 10, golden_thread);

static STOP: AtomicBool = AtomicBool::new(false);
static INTERRUPTIONS: AtomicU32 = AtomicU32::new(0);

/// Wakes every millisecond, more urgent than the rest, and fills the registers with its own numbers.
fn interfere() {
    let mut a = black_box(1.0e10f64);
    let mut b = black_box(-7.0e-3f32);
    while !STOP.load(SeqCst) {
        a = a * 1.000_001 - 3.0;
        b = b * 0.999 + 2.5;
        black_box((a, b));
        INTERRUPTIONS.fetch_add(1, SeqCst);
        sleep(1);
    }
}

hermes::thread!(INTERFERER, stack = 4096, priority = 5, interfere);

/// Shows a result and checks it, against the same alone and against the real constant.
fn check(name: &str, alone: f64, together: f64, exact: f64, tolerance: f64) {
    let error = if together > exact {
        together - exact
    } else {
        exact - together
    };
    println!("{:30} {:.6} (error {:.1e})", name, together, error);
    assert_eq!(
        alone.to_bits(),
        together.to_bits(),
        "{} changed by running among others",
        name
    );
    assert!(error < tolerance, "{} is too far off", name);
}

fn entry() {
    println!("Hermes FPU sample: four threads, each with its own floating point");
    // Alone first, on this thread, with nothing else to switch to. Each result goes through memory
    // as the threads' do: x87 keeps more bits than an f32 has until it's stored.
    pi_thread();
    e_thread();
    basel_thread();
    golden_thread();
    let (pi, e, basel, golden) = (*PI.lock(), *E.lock(), *BASEL.lock(), *GOLDEN.lock());
    println!("worked out alone; now all at once");

    INTERFERER.start();
    let workers = [&PI_WORKER, &E_WORKER, &BASEL_WORKER, &GOLDEN_WORKER];
    for worker in workers {
        worker.start();
    }
    for worker in workers {
        worker.join();
    }
    STOP.store(true, SeqCst);
    INTERFERER.join();
    assert!(INTERRUPTIONS.load(SeqCst) > 0, "nothing got in the way");

    check("pi (f64, Leibniz):", pi, *PI.lock(), core::f64::consts::PI, 1e-4);
    check("e (f64, compound interest):", e, *E.lock(), core::f64::consts::E, 1e-4);
    check(
        "pi (f32, Basel):",
        basel.into(),
        (*BASEL.lock()).into(),
        core::f64::consts::PI,
        1e-3,
    );
    let phi = (1.0 + 2.236_067_977_499_79) / 2.0;
    check("golden ratio (f32):", golden.into(), (*GOLDEN.lock()).into(), phi, 1e-5);
    println!("all four match, to the bit, what they were alone");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
