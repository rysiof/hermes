//! A change of protection lets go of the lock between one page and the next, so the thread making it can
//! be moved to another CPU half way. The one it ends up on is the one that tells the others, and has to
//! forget the pages that changed before it came there as much as any of them: the thread's own next write
//! to the first page faults. See §7.80 of the design.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use hermes::mm::{self, MapFlags};
use hermes::smp::{cpu_bit, current_cpu};
use hermes::sync::Semaphore;
use hermes::thread::{set_current_cpu_mask, sleep};
use hermes::time::Timeout;

const PAGE: usize = 4096;
/// Enough for a change of them all to be easily hit in the middle.
const PAGES: usize = 200;
/// How long anything gets to happen, in ms: a lot, for a busy host.
const PATIENCE: u32 = 60_000;

/// How many turns of its loop the watching thread waits, from the start of a change, before it has the
/// first CPU taken away from under it, and how many the last change took.
static WAIT: AtomicUsize = AtomicUsize::new(usize::MAX);
static TOOK: AtomicUsize = AtomicUsize::new(0);
// Each of these is the number of the last attempt to have come as far as it says, and only goes up. A flag could
// go up and down again while the thread that looks for it isn't running, as a CPU is the host's to give.
/// The change is about to be made.
static STARTED: AtomicUsize = AtomicUsize::new(0);
/// It's been made.
static ENDED: AtomicUsize = AtomicUsize::new(0);
/// The watching thread knows that.
static SEEN: AtomicUsize = AtomicUsize::new(0);
/// The first CPU was taken away during it.
static TAKEN_FOR: AtomicUsize = AtomicUsize::new(0);
/// Nothing came of it, and the first CPU isn't kept any longer.
static OVER: AtomicUsize = AtomicUsize::new(0);
static TAKE: Semaphore = Semaphore::new(0, 1);

fn until(what: &str, done: impl Fn() -> bool) {
    let mut spins = 0u64;
    let mut slept = 0;
    while !done() {
        spins += 1;
        if spins.is_multiple_of(1 << 16) {
            sleep(1);
            slept += 1;
            assert!(slept < PATIENCE, "waited too long for {what}");
        }
        core::hint::spin_loop();
    }
}

/// On the first CPU, above the thread that's changing pages there, which has to go on somewhere else.
fn takes_the_cpu() {
    loop {
        TAKE.take(Timeout::Forever).unwrap();
        while OVER.load(SeqCst) < TAKEN_FOR.load(SeqCst) {
            core::hint::spin_loop();
        }
    }
}

/// On a CPU of its own, timing the change.
fn watches() {
    for attempt in 1.. {
        while STARTED.load(SeqCst) < attempt {
            core::hint::spin_loop();
        }
        let wait = WAIT.load(SeqCst);
        let mut turns = 0;
        while ENDED.load(SeqCst) < attempt {
            turns += 1;
            if turns == wait {
                TAKEN_FOR.store(attempt, SeqCst);
                TAKE.give();
            }
            core::hint::spin_loop();
        }
        // None, if this didn't run until it was all over, which says nothing of how long it took.
        if turns > 0 {
            TOOK.store(turns, SeqCst);
        }
        SEEN.store(attempt, SeqCst);
    }
}

hermes::thread!(TAKER, stack = 8192, priority = 9, takes_the_cpu);
hermes::thread!(WATCHER, stack = 8192, priority = 10, watches);

fn write_every_page(memory: *mut u8) {
    for page in (0..PAGES).rev() {
        // SAFETY: mapped, and writable whenever this is called.
        unsafe { memory.add(page * PAGE).write_volatile(page as u8) };
    }
}

/// Makes every page read-only, starting on CPU 0 with both CPUs' TLBs having them all writable, and
/// says if this thread was moved to CPU 1 as it did.
fn make_read_only(memory: *mut u8, attempt: usize) -> bool {
    set_current_cpu_mask(cpu_bit(1));
    write_every_page(memory);
    set_current_cpu_mask(cpu_bit(0));
    write_every_page(memory);
    set_current_cpu_mask(cpu_bit(0) | cpu_bit(1));
    let started_on = current_cpu();
    STARTED.store(attempt, SeqCst);
    // SAFETY: only this thread uses them, and it knows.
    unsafe { mm::protect(memory, PAGES * PAGE, MapFlags::READ) }.unwrap();
    let finished_on = current_cpu();
    ENDED.store(attempt, SeqCst);
    until("the watching thread", || SEEN.load(SeqCst) == attempt);
    (started_on, finished_on) == (0, 1)
}

hermes::ktest! {
    fn breaks_the_rule() {
        let memory = mm::map_anon(PAGES * PAGE, MapFlags::RW).unwrap();
        TAKER.set_cpu_mask(cpu_bit(0));
        TAKER.start();
        WATCHER.set_cpu_mask(cpu_bit(2));
        WATCHER.start();
        // Once with nothing in the way, for how long that takes.
        make_read_only(memory, 1);
        for attempt in 2..20_000 {
            // SAFETY: as in `make_read_only`.
            unsafe { mm::protect(memory, PAGES * PAGE, MapFlags::RW) }.unwrap();
            // Somewhere in the middle half of it, going by the last one, which nothing got in the way of.
            let took = TOOK.load(SeqCst);
            WAIT.store((took / 4 + took / 2 * (attempt % 16) / 16).max(1), SeqCst);
            if make_read_only(memory, attempt) && current_cpu() == 1 {
                hermes::println!("moved half way, at attempt {attempt}");
                // SAFETY: not at all, deliberately. It faults, and the image ends.
                unsafe { memory.write_volatile(1) };
                hermes::println!("still here, so nothing stopped it");
                return;
            }
            // Not moved: the first CPU back, and again.
            OVER.store(attempt, SeqCst);
        }
        hermes::println!("never moved in the middle of it");
    }
}

hermes::ktest_main!("guard");
