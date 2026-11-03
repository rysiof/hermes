//! Interrupts, threads and a work queue working together, on any board:
//!
//! A timer-like interrupt defers its processing to a work item, which hands a reading
//! to a higher-priority thread through a semaphore.
//!
//!     bazel run //samples/sensor:sensor_qemu_riscv64
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
// Cortex-M0 and RV32E can't add atomically by themselves, and this does it for them.
use hermes::sync::{Mutex, Semaphore};
use hermes::thread::sleep;
use hermes::time::{Timeout, uptime_millis};
use hermes::workq::Work;
use hermes::{ExitCode, irq, println};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const READINGS: u32 = 5;

static LATEST: AtomicU32 = AtomicU32::new(0);
static READY: Semaphore = Semaphore::new(0, 1);
static CONSOLE: Mutex = Mutex::new();

/// Interrupt context: as little as possible.
fn on_sensor_interrupt() {
    SAMPLE.submit();
}

/// Work queue context: can take its time, but not block anyone urgent.
fn sample() {
    LATEST.fetch_add(10, SeqCst);
    READY.give();
}

static SAMPLE: Work = Work::new(sample);

/// A thread: reacts to each new reading.
fn report() {
    for _ in 0..READINGS {
        READY.take(Timeout::Forever).unwrap();
        CONSOLE.lock(Timeout::Forever).unwrap();
        println!("[{:5} ms] reading: {}", uptime_millis(), LATEST.load(SeqCst));
        CONSOLE.unlock().unwrap();
    }
}

hermes::thread!(REPORTER, stack = 4096, priority = 4, report);

fn entry() {
    println!("Hermes sensor sample, {} readings", READINGS);
    irq::connect(irq::SOFT_LINE, 1, on_sensor_interrupt).unwrap();
    REPORTER.start();
    while !REPORTER.is_finished() {
        irq::raise_soft();
        sleep(10);
    }
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
