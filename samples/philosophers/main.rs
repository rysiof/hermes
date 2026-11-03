//! Zephyr's dining philosophers: five threads around a table, a mutex for each fork between two of
//! them. Each thinks, takes the two forks next to it, eats, and puts them back, a few times over.
//!
//! Taking the lower-numbered fork first is what keeps them out of deadlock: the last philosopher
//! reaches the other way from the rest, so they can never all hold one fork and wait for the next.
//! Each eats a fixed number of meals, and main reports once they've all finished.
//!
//!     bazel run //samples/philosophers:philosophers_qemu_riscv64
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::sync::Mutex;
use hermes::thread::{Thread, sleep};
use hermes::time::{Timeout, uptime_millis};
use hermes::{ExitCode, println};
// Cortex-M0 and RV32E can't add atomically by themselves, and this does it for them.
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const PHILOSOPHERS: usize = 5;
const MEALS: u32 = 3;

// Thumb-1 is dense, and the boards with little RAM have 16 KiB for all of it.
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 768 } else { 2048 };

static FORKS: [Mutex; PHILOSOPHERS] = [const { Mutex::new() }; PHILOSOPHERS];
static EATEN: [AtomicU32; PHILOSOPHERS] = [const { AtomicU32::new(0) }; PHILOSOPHERS];
/// Lines from different philosophers would mix otherwise, with several CPUs.
static CONSOLE: Mutex = Mutex::new();

macro_rules! say {
    ($($arg:tt)*) => {{
        CONSOLE.lock(Timeout::Forever).unwrap();
        println!("[{:5} ms] {}", uptime_millis(), format_args!($($arg)*));
        CONSOLE.unlock().unwrap();
    }};
}

/// The forks on either side of philosopher `id`, lower-numbered first.
fn forks(id: usize) -> (&'static Mutex, &'static Mutex) {
    let left = id;
    let right = (id + 1) % PHILOSOPHERS;
    (&FORKS[left.min(right)], &FORKS[left.max(right)])
}

fn dine(id: usize) {
    let (first, second) = forks(id);
    for meal in 1..=MEALS {
        // Different for each philosopher and meal, but the same every run.
        sleep(5 + ((id as u64 * 7 + meal as u64 * 3) % 11));
        first.lock(Timeout::Forever).unwrap();
        second.lock(Timeout::Forever).unwrap();
        say!("philosopher {} eats meal {}", id, meal);
        sleep(3 + id as u64);
        EATEN[id].fetch_add(1, SeqCst);
        second.unlock().unwrap();
        first.unlock().unwrap();
    }
    say!("philosopher {} is full", id);
}

fn p0() {
    dine(0);
}

fn p1() {
    dine(1);
}

fn p2() {
    dine(2);
}

fn p3() {
    dine(3);
}

fn p4() {
    dine(4);
}

// Different priorities, as in Zephyr's, all above main's.
hermes::thread!(P0, stack = THREAD_STACK, priority = 6, p0);
hermes::thread!(P1, stack = THREAD_STACK, priority = 7, p1);
hermes::thread!(P2, stack = THREAD_STACK, priority = 8, p2);
hermes::thread!(P3, stack = THREAD_STACK, priority = 9, p3);
hermes::thread!(P4, stack = THREAD_STACK, priority = 10, p4);

static TABLE: [&Thread; PHILOSOPHERS] = [&P0, &P1, &P2, &P3, &P4];

fn entry() {
    println!(
        "Dining philosophers: {} at the table, {} meals each",
        PHILOSOPHERS, MEALS
    );
    for philosopher in TABLE {
        philosopher.start();
    }
    for philosopher in TABLE {
        philosopher.join();
    }
    for (id, eaten) in EATEN.iter().enumerate() {
        println!("philosopher {} ate {} meals", id, eaten.load(SeqCst));
    }
    let total: u32 = EATEN.iter().map(|eaten| eaten.load(SeqCst)).sum();
    println!("{} meals in all, and nobody starved", total);
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
