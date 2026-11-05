//! An image with no threads: main on the boot stack, interrupts, polled work queues.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes::irq;
use hermes::sync::{Semaphore, WaitError};
use hermes::time::{Timeout, millis_to_ticks, now, sleep};
use hermes::workq::{DelayableWork, Work, run_pending};
use hermes_kcore::work::Submit;

static COUNT: AtomicU32 = AtomicU32::new(0);

fn count_up() {
    COUNT.fetch_add(1, SeqCst);
}

static WORK: Work = Work::new(count_up);
static DELAYED: DelayableWork = DelayableWork::new(count_up);
static SEM: Semaphore = Semaphore::new(0, 2);

fn on_soft_count() {
    COUNT.fetch_add(1, SeqCst);
}

fn on_soft_gives() {
    SEM.give();
}

fn on_soft_submits() {
    WORK.submit();
}

fn wait_for_count(expected: u32) {
    let deadline = now() + millis_to_ticks(5000);
    while COUNT.load(SeqCst) != expected {
        assert!(now() < deadline, "timed out");
        run_pending();
    }
}

hermes::ktest! {
    fn the_image_really_has_no_threads() {
        assert!(!hermes_config::MULTITHREADING);
        assert!(!cfg!(CONFIG_MULTITHREADING));
    }

    fn interrupts_are_delivered() {
        COUNT.store(0, SeqCst);
        irq::connect(irq::SOFT_LINE, 1, on_soft_count).unwrap();
        irq::raise_soft();
        wait_for_count(1);
        irq::disconnect(irq::SOFT_LINE);
    }

    fn sleep_waits_on_the_timer() {
        let before = now();
        sleep(10);
        let elapsed = now() - before;
        assert!(elapsed >= millis_to_ticks(10), "slept {} ticks", elapsed);
        assert!(elapsed < millis_to_ticks(5000), "slept {} ticks", elapsed);
    }

    // verifies: HRM-SEM-004
    fn a_semaphore_can_be_taken_after_an_interrupt_gives_it() {
        irq::connect(irq::SOFT_LINE, 1, on_soft_gives).unwrap();
        irq::raise_soft();
        SEM.take(Timeout::from_millis(1000)).unwrap();
        irq::disconnect(irq::SOFT_LINE);
    }

    fn semaphore_timeouts_still_work() {
        assert_eq!(SEM.take(Timeout::NoWait), Err(WaitError::WouldBlock));
        let before = now();
        assert_eq!(SEM.take(Timeout::from_millis(5)), Err(WaitError::TimedOut));
        assert!(now() - before >= millis_to_ticks(5));
    }

    fn work_runs_only_when_the_main_loop_drains_it() {
        COUNT.store(0, SeqCst);
        assert_eq!(WORK.submit(), Submit::Enqueue);
        assert_eq!(COUNT.load(SeqCst), 0);
        assert_eq!(run_pending(), 1);
        assert_eq!(COUNT.load(SeqCst), 1);
        assert_eq!(run_pending(), 0);
    }

    fn an_interrupt_can_defer_work_to_the_main_loop() {
        COUNT.store(0, SeqCst);
        irq::connect(irq::SOFT_LINE, 1, on_soft_submits).unwrap();
        irq::raise_soft();
        wait_for_count(1);
        irq::disconnect(irq::SOFT_LINE);
    }

    fn delayed_work_goes_on_the_queue_when_due() {
        COUNT.store(0, SeqCst);
        let before = now();
        DELAYED.schedule(10);
        assert_eq!(run_pending(), 0, "too early");
        wait_for_count(1);
        assert!(now() - before >= millis_to_ticks(10));
    }
}

hermes::ktest_main!("single");
