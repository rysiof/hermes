//! A thread that gets the CPU keeps it for a whole slice, wherever in the alarm's period that was.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::thread::yield_now;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 640 } else { 2048 };
/// More than a period of the alarm, in steps of a tick, to land at each point in it.
const ROUNDS: u64 = 2 * hermes_config::TIMESLICE_TICKS as u64 + 2;

static BACK: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);
static SHORTEST: AtomicU32 = AtomicU32::new(u32::MAX);

fn spin_for(ticks: u64) {
    let end = hermes::time::now() + ticks;
    while hermes::time::now() < end {}
}

/// Gives up the CPU a different time after each alarm.
fn giver() {
    for round in 0..ROUNDS {
        spin_for(round);
        yield_now();
        // Only a slice running out brings this back, as the other doesn't yield until it sees this.
        BACK.store(true, SeqCst);
        yield_now();
    }
    DONE.store(true, SeqCst);
}

/// Timed from getting the CPU until the slice has gone and the other has run.
fn taker() {
    while !DONE.load(SeqCst) {
        let start = hermes::time::now();
        while !BACK.load(SeqCst) && !DONE.load(SeqCst) {}
        if !DONE.load(SeqCst) {
            let kept = (hermes::time::now() - start) as u32;
            SHORTEST.store(kept.min(SHORTEST.load(SeqCst)), SeqCst);
        }
        BACK.store(false, SeqCst);
        yield_now();
    }
}

hermes::thread!(GIVER, stack = THREAD_STACK, priority = 5, giver);
hermes::thread!(TAKER, stack = THREAD_STACK, priority = 5, taker);

hermes::ktest! {
    fn a_fresh_slice_is_a_whole_one() {
        hermes::thread::sched_lock();
        GIVER.start();
        TAKER.start();
        hermes::thread::sched_unlock();
        GIVER.join();
        TAKER.join();
        let shortest = SHORTEST.load(SeqCst);
        // A tick less, for not knowing how far through its first one the thread started.
        let least = hermes_config::TIMESLICE_TICKS - 1;
        assert!(shortest != u32::MAX && shortest >= least, "kept the CPU for {} ticks", shortest);
    }
}

hermes::ktest_main!("slice");
