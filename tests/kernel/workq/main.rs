//! Work queues with threads.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::irq;
use hermes::sync::Semaphore;
use hermes::thread::sleep;
use hermes::time::Timeout;
use hermes::workq::{CancelError, DelayableWork, Work, system_queue};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::work::Submit;

// Thumb-1 is dense, and a Cortex-M0 has 16 KiB of RAM for all of this.
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 640 } else { 4096 };

fn wait_until(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = hermes::time::now() + hermes::time::millis_to_ticks(5_000);
    while !condition() {
        assert!(hermes::time::now() < deadline, "timed out waiting: {}", what);
        sleep(1);
    }
}

static COUNT: AtomicU32 = AtomicU32::new(0);

fn count_up() {
    COUNT.fetch_add(1, SeqCst);
}

static SIMPLE: Work = Work::new(count_up);

static ON_USER_QUEUE: AtomicBool = AtomicBool::new(false);

fn mark_user_queue() {
    ON_USER_QUEUE.store(true, SeqCst);
}

static USER_WORK: Work = Work::new(mark_user_queue);

hermes::workqueue!(USER_Q, stack = THREAD_STACK, priority = 6);

static BLOCK: Semaphore = Semaphore::new(0, 1);
static STARTED: AtomicBool = AtomicBool::new(false);

fn blocks_until_released() {
    STARTED.store(true, SeqCst);
    BLOCK.take(Timeout::Forever).unwrap();
    COUNT.fetch_add(1, SeqCst);
}

static BLOCKING: Work = Work::new(blocks_until_released);

fn submit_from_isr() {
    SIMPLE.submit();
}

static RESUBMITS: AtomicU32 = AtomicU32::new(0);

fn resubmit_three_times() {
    if RESUBMITS.fetch_add(1, SeqCst) < 2 {
        SELF_SUBMITTING.submit();
    }
}

static SELF_SUBMITTING: Work = Work::new(resubmit_three_times);

static SELF_CANCEL: AtomicBool = AtomicBool::new(false);

fn cancels_itself() {
    SELF_CANCEL.store(SELF_CANCELLING.cancel_sync() == Err(CancelError::WouldDeadlock), SeqCst);
}

static SELF_CANCELLING: Work = Work::new(cancels_itself);

static DELAYED: DelayableWork = DelayableWork::new(count_up);
static DELAYED_2: DelayableWork = DelayableWork::new(count_up);

static HELD_LOW: Work = Work::new(count_up);

hermes::ktest! {
    fn submitted_work_runs_on_the_queue_thread() {
        COUNT.store(0, SeqCst);
        assert_eq!(SIMPLE.submit(), Submit::Enqueue);
        wait_until(|| COUNT.load(SeqCst) == 1, "work to run");
        wait_until(|| !SIMPLE.is_pending(), "work to go idle");
    }

    fn user_queues_run_their_own_work() {
        USER_Q.start();
        USER_WORK.submit_to(&USER_Q);
        wait_until(|| ON_USER_QUEUE.load(SeqCst), "user queue to run");
    }

    fn an_interrupt_handler_can_submit() {
        COUNT.store(0, SeqCst);
        irq::connect(irq::SOFT_LINE, 1, submit_from_isr).unwrap();
        irq::raise_soft();
        wait_until(|| COUNT.load(SeqCst) == 1, "the deferred work");
        irq::disconnect(irq::SOFT_LINE);
    }

    fn submitting_a_queued_item_is_a_no_op() {
        COUNT.store(0, SeqCst);
        // The queue's thread can't run this until main sleeps.
        hermes::thread::sched_lock();
        assert_eq!(HELD_LOW.submit(), Submit::Enqueue);
        assert_eq!(HELD_LOW.submit(), Submit::AlreadyQueued);
        hermes::thread::sched_unlock();
        wait_until(|| !HELD_LOW.is_pending(), "work to finish");
        assert_eq!(COUNT.load(SeqCst), 1);
    }

    fn submitting_a_running_item_runs_it_once_more() {
        COUNT.store(0, SeqCst);
        STARTED.store(false, SeqCst);
        BLOCKING.submit();
        wait_until(|| STARTED.load(SeqCst), "the handler to start");
        assert_eq!(BLOCKING.submit(), Submit::WillRerun);
        assert_eq!(BLOCKING.submit(), Submit::WillRerun);
        BLOCK.give();
        wait_until(|| COUNT.load(SeqCst) == 1, "the first run");
        BLOCK.give();
        wait_until(|| COUNT.load(SeqCst) == 2, "the rerun");
        wait_until(|| !BLOCKING.is_pending(), "the item to go idle");
        BLOCK.take(Timeout::NoWait).unwrap_err();
    }

    fn a_handler_can_resubmit_itself() {
        RESUBMITS.store(0, SeqCst);
        SELF_SUBMITTING.submit();
        wait_until(|| RESUBMITS.load(SeqCst) == 3 && !SELF_SUBMITTING.is_pending(), "the chain to end");
    }

    fn cancel_removes_a_queued_item() {
        COUNT.store(0, SeqCst);
        hermes::thread::sched_lock();
        SIMPLE.submit();
        assert!(!SIMPLE.cancel(), "wasn't running");
        hermes::thread::sched_unlock();
        sleep(10);
        assert_eq!(COUNT.load(SeqCst), 0);
        assert!(!SIMPLE.is_pending());
    }

    fn cancel_sync_waits_for_the_handler() {
        COUNT.store(0, SeqCst);
        STARTED.store(false, SeqCst);
        BLOCKING.submit();
        wait_until(|| STARTED.load(SeqCst), "the handler to start");
        assert!(BLOCKING.cancel(), "is running");
        BLOCK.give();
        BLOCKING.cancel_sync().unwrap();
        assert_eq!(COUNT.load(SeqCst), 1, "the handler finished before cancel_sync returned");
        assert!(!BLOCKING.is_pending());
    }

    fn cancel_sync_from_own_handler_reports_deadlock() {
        SELF_CANCEL.store(false, SeqCst);
        SELF_CANCELLING.submit();
        wait_until(|| !SELF_CANCELLING.is_pending(), "the handler");
        assert!(SELF_CANCEL.load(SeqCst));
    }

    fn flush_waits_for_everything_already_submitted() {
        COUNT.store(0, SeqCst);
        STARTED.store(false, SeqCst);
        BLOCKING.submit();
        SIMPLE.submit();
        wait_until(|| STARTED.load(SeqCst), "the handler to start");
        BLOCK.give();
        system_queue().flush().unwrap();
        assert_eq!(COUNT.load(SeqCst), 2);
    }

    fn delayed_work_waits_then_runs() {
        COUNT.store(0, SeqCst);
        let before = hermes::time::now();
        DELAYED.schedule(20);
        assert_eq!(COUNT.load(SeqCst), 0);
        wait_until(|| COUNT.load(SeqCst) == 1, "the delayed work");
        assert!(hermes::time::now() - before >= hermes::time::millis_to_ticks(20));
    }

    fn rescheduling_replaces_the_delay() {
        COUNT.store(0, SeqCst);
        DELAYED.schedule(5);
        DELAYED.schedule(50);
        sleep(20);
        assert_eq!(COUNT.load(SeqCst), 0);
        wait_until(|| COUNT.load(SeqCst) == 1, "the delayed work");
    }

    fn cancelling_a_delay_stops_it() {
        COUNT.store(0, SeqCst);
        DELAYED_2.schedule(10);
        assert!(DELAYED_2.is_pending());
        DELAYED_2.cancel_sync().unwrap();
        assert!(!DELAYED_2.is_pending());
        sleep(30);
        assert_eq!(COUNT.load(SeqCst), 0);
    }
}

hermes::ktest_main!("workq");
