//! Several CPUs really at once: counting the primes below 200 000, split between them.
//!
//! First each CPU gets a thread of its own, kept there by a CPU mask, and a quarter of the range.
//! Then the range is cut into small chunks, and four threads that may run anywhere take the next
//! chunk as they get free, so the CPUs share the work out between them. A spinlock keeps the
//! shared total, and each worker notes the CPU that counted each part.
//!
//!     bazel run //samples/smp:smp_qemu_riscv64_smp
#![no_std]
#![no_main]

use hermes::smp::{ALL_CPUS, cpu_bit, current_cpu, online_cpus};
use hermes::sync::SpinLock;
use hermes::thread::{Thread, set_current_cpu_mask};
use hermes::{ExitCode, println};

const CPUS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;
const LIMIT: u32 = 200_000;
/// There are this many primes below `LIMIT`.
const PRIMES_BELOW_LIMIT: u32 = 17_984;
const CHUNK: u32 = 5_000;
const CHUNKS: usize = (LIMIT / CHUNK) as usize;

fn is_prime(n: u32) -> bool {
    if n < 2 {
        return false;
    }
    if n.is_multiple_of(2) {
        return n == 2;
    }
    let mut d = 3;
    while d * d <= n {
        if n.is_multiple_of(d) {
            return false;
        }
        d += 2;
    }
    true
}

fn count_primes(from: u32, to: u32) -> u32 {
    (from..to).filter(|&n| is_prime(n)).count() as u32
}

/// What the workers found, all of it changed under the one lock.
#[derive(Clone, Copy)]
struct Results {
    total: u32,
    /// For each pinned worker: the CPU it ran on, and its count.
    pinned: [Option<(usize, u32)>; CPUS],
    /// How many chunks each CPU counted.
    chunks_on: [u32; CPUS],
    next_chunk: usize,
}

static RESULTS: SpinLock<Results> = SpinLock::new(Results {
    total: 0,
    pinned: [None; CPUS],
    chunks_on: [0; CPUS],
    next_chunk: 0,
});

// ---- One quarter each, on a CPU each.

fn quarter(index: usize) -> (u32, u32) {
    let size = LIMIT / CPUS as u32;
    (index as u32 * size, (index as u32 + 1) * size)
}

fn count_quarter(index: usize) {
    let (from, to) = quarter(index);
    let count = count_primes(from, to);
    // It's pinned, so this is where all of it was counted.
    let cpu = current_cpu();
    let mut results = RESULTS.lock();
    results.total += count;
    results.pinned[index] = Some((cpu, count));
}

fn pinned_0() {
    count_quarter(0);
}
fn pinned_1() {
    count_quarter(1);
}
fn pinned_2() {
    count_quarter(2);
}
fn pinned_3() {
    count_quarter(3);
}

hermes::thread!(PINNED_0, stack = 4096, priority = 10, pinned_0);
hermes::thread!(PINNED_1, stack = 4096, priority = 10, pinned_1);
hermes::thread!(PINNED_2, stack = 4096, priority = 10, pinned_2);
hermes::thread!(PINNED_3, stack = 4096, priority = 10, pinned_3);

// ---- Small chunks, to whoever's free.

fn take_chunks() {
    loop {
        let chunk = {
            let mut results = RESULTS.lock();
            let chunk = results.next_chunk;
            if chunk == CHUNKS {
                return;
            }
            results.next_chunk += 1;
            chunk
        };
        let from = chunk as u32 * CHUNK;
        let count = count_primes(from, from + CHUNK);
        // It may have moved since it started, but it's on this one now, with the lock held.
        let mut results = RESULTS.lock();
        let cpu = current_cpu();
        results.total += count;
        results.chunks_on[cpu] += 1;
    }
}

hermes::thread!(SHARER_0, stack = 4096, priority = 10, take_chunks);
hermes::thread!(SHARER_1, stack = 4096, priority = 10, take_chunks);
hermes::thread!(SHARER_2, stack = 4096, priority = 10, take_chunks);
hermes::thread!(SHARER_3, stack = 4096, priority = 10, take_chunks);

fn run_all(threads: &[&'static Thread; CPUS]) {
    for thread in threads {
        thread.start();
    }
    for thread in threads {
        thread.join();
    }
}

fn entry() {
    println!(
        "Hermes SMP sample: {} CPUs online, counting primes below {}",
        online_cpus(),
        LIMIT
    );
    assert_eq!(online_cpus(), CPUS);

    // The main thread can be moved too, and is on the CPU it asked for when this returns.
    set_current_cpu_mask(cpu_bit(CPUS - 1));
    println!("main moved itself to CPU {}", current_cpu());
    set_current_cpu_mask(ALL_CPUS);

    println!("a quarter for each CPU:");
    let pinned = [&PINNED_0, &PINNED_1, &PINNED_2, &PINNED_3];
    for (cpu, thread) in pinned.iter().enumerate() {
        thread.set_cpu_mask(cpu_bit(cpu));
    }
    run_all(&pinned);
    let results = *RESULTS.lock();
    for (index, found) in results.pinned.iter().enumerate() {
        let (cpu, count) = found.expect("every worker reports");
        let (from, to) = quarter(index);
        assert_eq!(cpu, index, "a thread ran on a CPU it wasn't given");
        println!("  CPU {}: {:6} to {:6}: {} primes", cpu, from, to, count);
    }
    assert_eq!(results.total, PRIMES_BELOW_LIMIT);
    println!("  total {}", results.total);

    println!("{} chunks of {}, to whichever CPU is free:", CHUNKS, CHUNK);
    RESULTS.lock().total = 0;
    run_all(&[&SHARER_0, &SHARER_1, &SHARER_2, &SHARER_3]);
    let results = *RESULTS.lock();
    // How the chunks fell out depends on the host's timing, so this is different each time.
    for (cpu, chunks) in results.chunks_on.iter().enumerate() {
        println!("  CPU {}: {} chunks", cpu, chunks);
    }
    assert_eq!(results.chunks_on.iter().sum::<u32>(), CHUNKS as u32);
    assert_eq!(results.total, PRIMES_BELOW_LIMIT);
    println!("  total {}", results.total);

    println!("{} primes below {}, both ways", PRIMES_BELOW_LIMIT, LIMIT);
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
