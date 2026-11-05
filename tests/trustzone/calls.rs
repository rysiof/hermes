//! Calls into the Secure image from several threads at once, and a thread switched out while it's
//! inside one: with `ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS`, by the EXC_RETURN it kept, which says
//! Secure state; without, it isn't switched out at all. See docs/DESIGN.md §7.40.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::sync::Semaphore;
use hermes::thread::sleep;
use hermes::time::{Timeout, uptime_millis};
use hermes::tz;

const THREAD_STACK: usize = 2048;
const PREEMPTIBLE: bool = cfg!(CONFIG_ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS);

static FLAG: AtomicU32 = AtomicU32::new(0);
static SETTER_GO: Semaphore = Semaphore::new(0, 1);
static SET_AT: AtomicU32 = AtomicU32::new(0);

/// More urgent than main: sets the flag main's call into the Secure image is waiting for.
fn setter() {
    SETTER_GO.take(Timeout::Forever).unwrap();
    sleep(20);
    SET_AT.store(uptime_millis() as u32, SeqCst);
    FLAG.store(1, SeqCst);
}

hermes::thread!(SETTER, stack = THREAD_STACK, priority = 4, setter);

const WORKERS: usize = 3;
const ROUNDS: u32 = 150;
static WORKERS_GO: Semaphore = Semaphore::new(0, WORKERS as u32);
static WORKERS_DONE: Semaphore = Semaphore::new(0, WORKERS as u32);
static ADDED: AtomicU32 = AtomicU32::new(0);

/// Adds to the Secure image's counter, slowly, then sleeps, so that a more urgent worker waking
/// finds a less urgent one inside.
fn worker() {
    WORKERS_GO.take(Timeout::Forever).unwrap();
    for _ in 0..ROUNDS {
        tz::counter_add(1, 30_000).unwrap();
        ADDED.fetch_add(1, SeqCst);
        sleep(1);
    }
    WORKERS_DONE.give();
}

hermes::thread!(WORKER_A, stack = THREAD_STACK, priority = 5, worker);
hermes::thread!(WORKER_B, stack = THREAD_STACK, priority = 6, worker);
hermes::thread!(WORKER_C, stack = THREAD_STACK, priority = 7, worker);

hermes::ktest! {
    fn the_secure_image_speaks_this_abi() {
        tz::check_version().unwrap();
    }

    fn a_thread_inside_the_secure_image_and_what_runs_meanwhile() {
        SETTER.start();
        let started = uptime_millis();
        SETTER_GO.give();
        // Spins in Secure state, looking at FLAG, which only the setter sets, 20 ms from now.
        let looked = tz::wait_flag(FLAG.as_ptr() as usize, 50_000_000);
        let elapsed = uptime_millis() - started;
        if PREEMPTIBLE {
            // The setter ran while this thread was inside, so this thread was switched out in
            // Secure state, and came back there.
            let looked = looked.expect("the setter never ran while this thread was in the Secure image");
            assert!(looked > 1, "found it set at once");
            assert!(SET_AT.load(SeqCst) as u64 >= started + 20);
            SETTER.join();
        } else {
            // The scheduler was locked: the setter's time came and went while this thread was
            // inside, and it ran only after.
            assert_eq!(looked, Err(tz::Error::TimedOut));
            assert!(elapsed >= 30, "the call took {elapsed} ms, too short to tell");
            SETTER.join();
            // That it ran only after is the timeout above: the Secure image looked at FLAG all
            // through the call and never saw it set. Its clock can't say more, as the setter, more
            // urgent, runs the moment the lock goes, before this thread reads the clock for
            // `elapsed`, and the host can hold QEMU any time between the two.
            assert!(SET_AT.load(SeqCst) as u64 >= started + 20);
        }
        assert_eq!(FLAG.load(SeqCst), 1);
    }

    fn calls_from_several_threads_are_one_at_a_time() {
        let before = tz::counter_add(0, 0).unwrap();
        for worker in [&WORKER_A, &WORKER_B, &WORKER_C] {
            worker.start();
        }
        for _ in 0..WORKERS {
            WORKERS_GO.give();
        }
        for _ in 0..WORKERS {
            WORKERS_DONE.take(Timeout::Forever).unwrap();
        }
        let total = WORKERS as u32 * ROUNDS;
        assert_eq!(ADDED.load(SeqCst), total);
        assert_eq!(tz::counter_add(0, 0).unwrap(), before + total, "an addition was lost");
        assert_eq!(tz::overlaps().unwrap(), 0);
    }

    fn not_from_an_interrupt_handler() {
        static ANSWER: AtomicU32 = AtomicU32::new(0);
        fn in_handler() {
            ANSWER.store(if tz::check_version() == Err(tz::Error::InInterrupt) { 1 } else { 2 }, SeqCst);
        }
        hermes::irq::connect(hermes::irq::SOFT_LINE, 1, in_handler).unwrap();
        hermes::irq::raise_soft();
        for _ in 0..100 {
            if ANSWER.load(SeqCst) != 0 {
                break;
            }
            sleep(1);
        }
        assert_eq!(ANSWER.load(SeqCst), 1);
    }
}

hermes::ktest_main!("trustzone_calls");
