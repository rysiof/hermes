//! A thread that gets the CPU keeps it for a whole slice, wherever in the alarm's period that was.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::thread::yield_now;

const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 640 } else { 2048 };
/// More than a period of the alarm, in steps of a tick, to land at each point in it.
const ROUNDS: u64 = 2 * hermes_config::TIMESLICE_TICKS as u64 + 2;

static BACK: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);
/// The taker's holding on to the CPU, so that if anyone else has it, its slice ran out.
static HOLDING: AtomicBool = AtomicBool::new(false);
static SHORTEST: AtomicU32 = AtomicU32::new(u32::MAX);
static TIMED: AtomicU32 = AtomicU32::new(0);

fn spin_for(ticks: u64) {
    let end = hermes::time::now() + ticks;
    while hermes::time::now() < end {}
}

/// Gives up the CPU a different time after each alarm, and times how long the other had it, from before giving it up
/// to having it back. By this end's clock, as a host that stops QEMU can only make that longer: the other could have
/// lost its whole slice before it had looked at the clock.
fn giver() {
    for round in 0..ROUNDS {
        spin_for(round);
        let start = hermes::time::now();
        yield_now();
        let kept = (hermes::time::now() - start) as u32;
        // Not where the other was only on its way to giving up the CPU, or hadn't got to holding it, a slice having
        // run out on the way.
        if HOLDING.load(SeqCst) {
            SHORTEST.store(kept.min(SHORTEST.load(SeqCst)), SeqCst);
            // Only this writes it, and not every core has an instruction to add to it.
            TIMED.store(TIMED.load(SeqCst) + 1, SeqCst);
        }
        BACK.store(true, SeqCst);
        yield_now();
    }
    DONE.store(true, SeqCst);
}

/// Keeps the CPU until its slice has gone and the other has run.
fn taker() {
    while !DONE.load(SeqCst) {
        HOLDING.store(true, SeqCst);
        while !BACK.load(SeqCst) && !DONE.load(SeqCst) {}
        HOLDING.store(false, SeqCst);
        BACK.store(false, SeqCst);
        yield_now();
    }
}

hermes::thread!(GIVER, stack = THREAD_STACK, priority = 5, giver);
hermes::thread!(TAKER, stack = THREAD_STACK, priority = 5, taker);

hermes::ktest! {
    // verifies: HRM-SCHED-004
    fn a_fresh_slice_is_a_whole_one() {
        hermes::thread::sched_lock();
        GIVER.start();
        TAKER.start();
        hermes::thread::sched_unlock();
        GIVER.join();
        TAKER.join();
        let shortest = SHORTEST.load(SeqCst);
        let timed = TIMED.load(SeqCst);
        // Most of the rounds, so that most points in the alarm's period have been landed on.
        assert!(timed > ROUNDS as u32 / 2, "only {timed} rounds timed");
        // A tick less, for not knowing how far through its first one the thread started.
        let least = hermes_config::TIMESLICE_TICKS - 1;
        assert!(shortest >= least, "kept the CPU for {shortest} ticks");
    }
}

hermes::ktest_main!("slice");
