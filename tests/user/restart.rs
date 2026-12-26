//! A thread that's been ended is on its stack until its CPU has switched away from it. So it isn't said to have
//! finished before that, and whoever starts again what has finished, from an interrupt, doesn't do it too soon: not
//! in the interrupt that came in on the thread and ended it, nor in one that comes between the thread's own fault
//! and the switch, as one can on Cortex-M, where the switch is an exception less urgent than any interrupt.
//! See §7.25 of the design.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::sync::Timer;
use hermes::thread::{Thread, ThreadEnd, current, sleep};
use hermes::{irq, time};

const ROUNDS: usize = 50;
const PRIORITY: u8 = 20;
/// For everything a case does, in ms: a lot, for a busy host.
const PATIENCE: u64 = 40_000;

static DOMAIN: MemDomain = MemDomain::new();

struct Mine {
    /// How many times a thread has got to its entry.
    starts: AtomicUsize,
    count: AtomicUsize,
}

static MINE: UserData<Mine> = UserData::new(Mine {
    starts: AtomicUsize::new(0),
    count: AtomicUsize::new(0),
});
/// What a thread writes to and was never given.
static NOT_ITS: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

/// How often a thread was said to have finished to an interrupt that had come in on it.
static TOO_SOON: AtomicU32 = AtomicU32::new(0);
/// How many more times to start it again.
static LEFT: AtomicUsize = AtomicUsize::new(0);
static KILLED: AtomicUsize = AtomicUsize::new(0);
static ELSEWHERE: AtomicU32 = AtomicU32::new(0);

fn is_what_was_interrupted(thread: &'static Thread) -> bool {
    thread.id() == Some(current())
}

/// What a supervisor does, in an interrupt.
fn start_again_if_finished(thread: &'static Thread) {
    if thread.end().is_none() {
        return;
    }
    if is_what_was_interrupted(thread) {
        TOO_SOON.fetch_add(1, SeqCst);
    }
    if LEFT.load(SeqCst) > 0 {
        LEFT.fetch_sub(1, SeqCst);
        thread.start();
    }
}

fn counts() {
    MINE.starts.fetch_add(1, SeqCst);
    loop {
        MINE.count.fetch_add(1, SeqCst);
    }
}

hermes::user_thread!(COUNTS, stack = 8192, domain = &DOMAIN, priority = PRIORITY, counts);

/// Ends the thread each time it's got going, once in an interrupt that came in on it.
fn kills_then_starts_again() {
    let on_it = is_what_was_interrupted(&COUNTS);
    if MINE.starts.load(SeqCst) > KILLED.load(SeqCst) && (on_it || ELSEWHERE.load(SeqCst) != 0) {
        KILLED.fetch_add(1, SeqCst);
        COUNTS.kill();
        if on_it && COUNTS.is_finished() {
            TOO_SOON.fetch_add(1, SeqCst);
        }
    }
    start_again_if_finished(&COUNTS);
}

/// Where a thread goes whose first registers have been written over with those the one before it left.
#[cfg(CONFIG_CPU_CORTEX_M)]
extern "C" fn taken_over() -> ! {
    TAKEN_OVER.fetch_add(1, SeqCst);
    hermes::thread::exit(1)
}

static TAKEN_OVER: AtomicU32 = AtomicU32::new(0);

fn faults() {
    MINE.starts.fetch_add(1, SeqCst);
    // PendSV saves r4 to r11 where the frame a thread starts with goes: these would be its pc and xPSR.
    #[cfg(CONFIG_CPU_CORTEX_M)]
    // SAFETY: this thread ends at the store.
    unsafe {
        core::arch::asm!(
            "mov r10, r0",
            "mov r11, r1",
            "str r1, [r2]",
            "udf #0",
            in("r0") taken_over as *const () as usize & !1,
            in("r1") 1usize << 24,
            in("r2") NOT_ITS.region().start,
            options(noreturn)
        )
    };
    #[cfg(not(CONFIG_CPU_CORTEX_M))]
    NOT_ITS.store(1, SeqCst);
}

hermes::user_thread!(FAULTS, stack = 8192, domain = &DOMAIN, priority = PRIORITY, faults);

/// Has `thread` started `ROUNDS` times after the first by `watch`, which is on a timer, and whatever else starts it.
fn supervised(thread: &'static Thread, watch: &'static Timer) {
    let _ = DOMAIN.add_data(&MINE);
    MINE.starts.store(0, SeqCst);
    TOO_SOON.store(0, SeqCst);
    LEFT.store(ROUNDS, SeqCst);
    thread.start();
    watch.start(1, 1).unwrap();
    let give_up = time::uptime_millis() + PATIENCE;
    while LEFT.load(SeqCst) > 0 || !thread.is_finished() {
        assert!(
            time::uptime_millis() < give_up,
            "stuck, with {} to go",
            LEFT.load(SeqCst)
        );
        sleep(1);
    }
    watch.stop();
    assert_eq!(TOO_SOON.load(SeqCst), 0, "finished, and still on its stack");
    assert_eq!(
        MINE.starts.load(SeqCst),
        ROUNDS + 1,
        "it didn't start from its entry each time"
    );
}

fn killed_in_an_interrupt() {
    static WATCH: Timer = Timer::new(Some(kills_then_starts_again));
    KILLED.store(0, SeqCst);
    supervised(&COUNTS, &WATCH);
    assert_eq!(KILLED.load(SeqCst), ROUNDS + 1);
    assert_eq!(COUNTS.end(), Some(ThreadEnd::Killed));
}

hermes::ktest! {
    // verifies: HRM-THREAD-003
    fn a_thread_killed_by_an_interrupt_has_not_finished_until_that_is_done() {
        // The timer's interrupt is the first CPU's.
        #[cfg(CONFIG_SCHED_CPU_MASK)]
        COUNTS.set_cpu_mask(hermes::smp::cpu_bit(0));
        killed_in_an_interrupt();
    }

    // verifies: HRM-THREAD-003
    fn one_that_faulted_has_not_finished_in_an_interrupt_before_the_switch() {
        static WATCH: Timer = Timer::new(Some(|| start_again_if_finished(&FAULTS)));
        // Both interrupts on one CPU, as on two they could both find it finished, and one of them start it running.
        #[cfg(CONFIG_SCHED_CPU_MASK)]
        FAULTS.set_cpu_mask(hermes::smp::cpu_bit(0));
        irq::connect(irq::SOFT_LINE, 1, || start_again_if_finished(&FAULTS)).unwrap();
        irq::set_fault_test_hook(Some(irq::raise_soft));
        supervised(&FAULTS, &WATCH);
        irq::set_fault_test_hook(None);
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(TAKEN_OVER.load(SeqCst), 0, "it started where the thread before it said");
        assert!(matches!(FAULTS.end(), Some(ThreadEnd::Faulted { .. })));
        assert_eq!(NOT_ITS.load(SeqCst), 0);
    }
}

#[cfg(CONFIG_SCHED_CPU_MASK)]
mod smp {
    use super::*;

    hermes::ktest! {
        // verifies: HRM-THREAD-003
        fn one_killed_by_another_cpu_s_interrupt_has_not_finished_until_its_own_has_left_it() {
            COUNTS.set_cpu_mask(hermes::smp::cpu_bit(1));
            ELSEWHERE.store(1, SeqCst);
            killed_in_an_interrupt();
            ELSEWHERE.store(0, SeqCst);
        }
    }
}

hermes::ktest_main!("user_restart");
