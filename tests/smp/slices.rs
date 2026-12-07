//! Time slices of their own with several CPUs (`TIMESLICE_PER_THREAD` with `SMP`): on each CPU but the
//! boot one, at the same time, a pair of threads at one priority, one with a long slice and one with a
//! short one, the other way round on the next CPU. Each CPU's slices end by themselves, by its own threads'
//! lengths, and each thread's function is called for its own.
//!
//! As in `tests/libs:slices`, each thread spins on the clock and notes how long it was since it last had
//! the CPU, which is how long its partner had it. A stalled host only makes that longer, so the long slice
//! is asked of every stint, from below, and the short one only by seeing one that short among many.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::ThreadId;
use hermes::smp::{cpu_bit, current_cpu};
use hermes::thread::{Thread, current, slice, yield_now};
use hermes::time::{millis_to_ticks, now};

const CPUS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;
const THREAD_STACK: usize = 8192;
const LONG: u32 = 40;
const SHORT: u32 = 2;
/// What everyone else gets: more than `SHORT` and less than `LONG`.
const DEFAULT: u32 = hermes_config::TIMESLICE_TICKS;
const ROUNDS: u32 = 15;
const PAIRS: usize = 3;

/// One CPU's pair: its first thread has the short slice on odd CPUs and the long one on even.
struct Pair {
    ready: AtomicU32,
    turn: AtomicU32,
    stop: AtomicBool,
    /// The shortest time each of the two was seen away, which is how long the other had the CPU.
    away: [AtomicU32; 2],
    long_stints: AtomicU32,
    expired: [AtomicU32; 2],
    ids: [AtomicU32; 2],
    wrong_cpu: AtomicBool,
}

impl Pair {
    const fn new() -> Self {
        Self {
            ready: AtomicU32::new(0),
            turn: AtomicU32::new(u32::MAX),
            stop: AtomicBool::new(false),
            away: [AtomicU32::new(u32::MAX), AtomicU32::new(u32::MAX)],
            long_stints: AtomicU32::new(0),
            expired: [AtomicU32::new(0), AtomicU32::new(0)],
            ids: [AtomicU32::new(u32::MAX), AtomicU32::new(u32::MAX)],
            wrong_cpu: AtomicBool::new(false),
        }
    }
}

static PAIR: [Pair; PAIRS] = [const { Pair::new() }; PAIRS];

/// Which of the pair has the long slice: they swap from one CPU to the next.
fn long_one(pair: usize) -> usize {
    pair % 2
}

fn on_expiry(id: ThreadId) {
    for pair in &PAIR {
        for which in 0..2 {
            if pair.ids[which].load(SeqCst) == u32::from(id.0) {
                pair.expired[which].fetch_add(1, SeqCst);
            }
        }
    }
}

fn run(pair_index: usize, which: usize) {
    let pair = &PAIR[pair_index];
    let cpu = pair_index + 1;
    let long = which == long_one(pair_index);
    pair.ids[which].store(u32::from(current().0), SeqCst);
    slice::set_for_thread(current(), Some(if long { LONG } else { SHORT }), Some(on_expiry));
    // Takes effect the next time it's on the CPU, so nothing's counted until both have set theirs, and been
    // switched away from since.
    pair.ready.fetch_add(1, SeqCst);
    while pair.ready.load(SeqCst) < 2 {
        yield_now();
    }
    yield_now();
    let give_up = now() + millis_to_ticks(120_000);
    let mut last = None;
    let me = which as u32;
    while !pair.stop.load(SeqCst) {
        let time = now();
        assert!(time < give_up, "they haven't got through {ROUNDS} turns");
        if current_cpu() != cpu {
            pair.wrong_cpu.store(true, SeqCst);
        }
        if pair.turn.swap(me, SeqCst) != me {
            if pair.stop.load(SeqCst) {
                break;
            }
            if let Some(last) = last {
                // Away for as long as the other had the CPU.
                pair.away[which].fetch_min((now() - last) as u32, SeqCst);
                if !long {
                    let stints = pair.long_stints.fetch_add(1, SeqCst) + 1;
                    let short_seen = pair.away[1 - which].load(SeqCst) < DEFAULT;
                    if stints >= ROUNDS && short_seen {
                        pair.stop.store(true, SeqCst);
                    }
                }
            }
        }
        last = Some(time);
    }
}

macro_rules! pair_threads {
    ($($name:ident $pair:literal $which:literal),+) => { $(
        #[allow(non_snake_case)]
        mod $name {
            use super::*;
            fn entry() {
                run($pair, $which);
            }
            hermes::thread!(THREAD, stack = THREAD_STACK, priority = 5, entry);
            pub static IT: &Thread = &THREAD;
        }
    )+ };
}

pair_threads!(P0A 0 0, P0B 0 1, P1A 1 0, P1B 1 1, P2A 2 0, P2B 2 1);

static THREADS: [[&Thread; 2]; PAIRS] = [[P0A::IT, P0B::IT], [P1A::IT, P1B::IT], [P2A::IT, P2B::IT]];

hermes::ktest! {
    // verifies: HRM-SCHED-004
    fn each_cpu_slices_its_own_threads_by_their_own_lengths() {
        assert_eq!(CPUS, PAIRS + 1);
        for (pair, threads) in THREADS.iter().enumerate() {
            for thread in threads {
                thread.set_cpu_mask(cpu_bit(pair + 1));
                thread.start();
            }
        }
        for threads in &THREADS {
            for thread in threads {
                thread.join();
            }
        }
        for (index, pair) in PAIR.iter().enumerate() {
            let long = long_one(index);
            let short = 1 - long;
            // While the short one was away, the long one had the CPU, and the other way round.
            let long_had = pair.away[short].load(SeqCst);
            let short_had = pair.away[long].load(SeqCst);
            assert!(!pair.wrong_cpu.load(SeqCst), "pair {index} left its CPU");
            assert!(long_had >= LONG, "CPU {}: the long one had just {long_had} ticks in a stint", index + 1);
            assert!(short_had < DEFAULT, "CPU {}: the short one never had less than {short_had}", index + 1);
            let (long_ended, short_ended) = (pair.expired[long].load(SeqCst), pair.expired[short].load(SeqCst));
            assert!(short_ended >= ROUNDS, "CPU {}: the short one's slice ended {short_ended} times", index + 1);
            assert!(long_ended >= ROUNDS - 1, "CPU {}: the long one's slice ended {long_ended} times", index + 1);
        }
    }
}

hermes::ktest_main!("smp_slices");
