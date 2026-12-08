//! Triggered work, `k_work_poll`: work submitted to its queue by an event or a timeout, whichever comes
//! first. The system queue is above main's priority, so what it's been given has run by the time main
//! goes on; `SLOW` is below, so what it's been given is still queued until main sleeps.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::{in_interrupt, until};
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::SeqCst};
use hermes::poll::{PollError, PollEvent, PollSignal, PollState, TriggerError, TriggeredWork};
use hermes::sync::Semaphore;
use hermes::thread::sleep;
use hermes::time::{Timeout, millis_to_ticks, now};

hermes::workqueue!(SLOW, stack = 4096, priority = 20);

static SEMAPHORE: Semaphore = Semaphore::new(0, 4);
static OTHER: Semaphore = Semaphore::new(0, 4);
static SIGNAL: PollSignal = PollSignal::new();

static RUNS: AtomicU32 = AtomicU32::new(0);
/// What the handler found: 1 for an event, 2 for a timeout, 3 for nothing at all.
static RESULT: AtomicU32 = AtomicU32::new(0);
static SIGNALED: AtomicI32 = AtomicI32::new(0);
static RAN_AT: AtomicU32 = AtomicU32::new(0);

static WORK: TriggeredWork<2> = TriggeredWork::new(handler);

fn handler() {
    RAN_AT.store(now() as u32, SeqCst);
    RESULT.store(
        match WORK.result() {
            Some(Ok(())) => 1,
            Some(Err(PollError::TimedOut)) => 2,
            _ => 3,
        },
        SeqCst,
    );
    if let Some(events) = WORK.events()
        && let PollState::Signaled(result) = events[1].state()
    {
        SIGNALED.store(result, SeqCst);
    }
    RUNS.fetch_add(1, SeqCst);
}

fn events() -> [PollEvent; 2] {
    [PollEvent::semaphore(&SEMAPHORE), PollEvent::signal(&SIGNAL)]
}

fn reset() {
    RUNS.store(0, SeqCst);
    RESULT.store(0, SeqCst);
    SIGNALED.store(0, SeqCst);
    SIGNAL.reset();
    while SEMAPHORE.take(Timeout::NoWait).is_ok() {}
    while OTHER.take(Timeout::NoWait).is_ok() {}
}

hermes::ktest! {
    fn an_event_submits_it_and_nothing_does_before() {
        reset();
        WORK.submit(events(), Timeout::Forever).unwrap();
        assert!(WORK.is_waiting());
        assert_eq!(WORK.result(), None);
        sleep(20);
        assert_eq!(RUNS.load(SeqCst), 0, "it ran with nothing ready");
        SEMAPHORE.give();
        until(|| RUNS.load(SeqCst) == 1);
        assert_eq!(RESULT.load(SeqCst), 1);
        assert!(!WORK.is_waiting());
        // Nothing is taken: the unit is still there for whoever wants it.
        assert_eq!(SEMAPHORE.count(), 1);
        // And it doesn't go again by itself.
        SEMAPHORE.give();
        sleep(10);
        assert_eq!(RUNS.load(SeqCst), 1);
    }

    fn an_interrupt_handler_can_be_what_submits_it() {
        reset();
        WORK.submit(events(), Timeout::Forever).unwrap();
        in_interrupt(|| SIGNAL.raise(-7));
        until(|| RUNS.load(SeqCst) == 1);
        assert_eq!(RESULT.load(SeqCst), 1);
        assert_eq!(SIGNALED.load(SeqCst), -7, "the events say which it was");
    }

    fn the_timeout_submits_it_when_nothing_comes() {
        reset();
        let start = now();
        WORK.submit(events(), Timeout::from_millis(30)).unwrap();
        until(|| RUNS.load(SeqCst) == 1);
        assert_eq!(RESULT.load(SeqCst), 2);
        assert!(
            u64::from(RAN_AT.load(SeqCst).wrapping_sub(start as u32)) >= millis_to_ticks(30),
            "it ran before its time"
        );
        // A later event finds nothing waiting.
        SEMAPHORE.give();
        sleep(10);
        assert_eq!(RUNS.load(SeqCst), 1);
    }

    fn an_event_first_means_the_timeout_never_counts() {
        reset();
        WORK.submit(events(), Timeout::from_millis(30)).unwrap();
        SEMAPHORE.give();
        until(|| RUNS.load(SeqCst) == 1);
        sleep(60);
        assert_eq!(RUNS.load(SeqCst), 1, "the timeout ran it again");
        assert_eq!(RESULT.load(SeqCst), 1);
    }

    fn ready_already_or_no_wait_runs_it_now() {
        reset();
        SEMAPHORE.give();
        WORK.submit(events(), Timeout::Forever).unwrap();
        assert_eq!(RUNS.load(SeqCst), 1);
        assert_eq!(RESULT.load(SeqCst), 1);
        SEMAPHORE.take(Timeout::NoWait).unwrap();
        WORK.submit(events(), Timeout::NoWait).unwrap();
        assert_eq!(RUNS.load(SeqCst), 2);
        assert_eq!(RESULT.load(SeqCst), 2);
    }

    fn a_cancelled_wait_never_runs() {
        reset();
        assert_eq!(WORK.cancel(), Err(TriggerError::NotWaiting));
        WORK.submit(events(), Timeout::from_millis(20)).unwrap();
        assert_eq!(WORK.cancel(), Ok(()));
        assert_eq!(WORK.cancel(), Err(TriggerError::NotWaiting));
        SEMAPHORE.give();
        sleep(40);
        assert_eq!(RUNS.load(SeqCst), 0, "a cancelled wait ran");
    }

    fn submitting_again_replaces_the_wait() {
        static ON_OTHER: TriggeredWork<1> = TriggeredWork::new(handler_other);
        fn handler_other() {
            RUNS.fetch_add(10, SeqCst);
        }
        reset();
        ON_OTHER.submit([PollEvent::semaphore(&SEMAPHORE)], Timeout::from_millis(20)).unwrap();
        ON_OTHER.submit([PollEvent::semaphore(&OTHER)], Timeout::Forever).unwrap();
        SEMAPHORE.give();
        sleep(40);
        assert_eq!(RUNS.load(SeqCst), 0, "the wait it replaced ran it, or its timeout did");
        OTHER.give();
        until(|| RUNS.load(SeqCst) == 10);
    }

    fn a_wait_replaced_by_one_ready_already_leaves_nothing_registered() {
        static ON_EITHER: TriggeredWork<1> = TriggeredWork::new(handler_either);
        fn handler_either() {
            RUNS.fetch_add(1, SeqCst);
        }
        reset();
        ON_EITHER.submit([PollEvent::semaphore(&OTHER)], Timeout::Forever).unwrap();
        SEMAPHORE.give();
        ON_EITHER.submit([PollEvent::semaphore(&SEMAPHORE)], Timeout::Forever).unwrap();
        assert_eq!(RUNS.load(SeqCst), 1);
        // The whole table is free for main's own poll, which times out rather than finding no room: the wait
        // replaced has nothing left in it, before anything it waited for could have cleared it.
        SEMAPHORE.take(Timeout::NoWait).unwrap();
        let mut all = [
            PollEvent::semaphore(&SEMAPHORE),
            PollEvent::semaphore(&OTHER),
            PollEvent::semaphore(&SEMAPHORE),
            PollEvent::semaphore(&OTHER),
            PollEvent::semaphore(&SEMAPHORE),
            PollEvent::semaphore(&OTHER),
        ];
        assert_eq!(hermes::poll::poll(&mut all, Timeout::Ticks(1)), Err(PollError::TimedOut));
        OTHER.give();
        sleep(10);
        assert_eq!(RUNS.load(SeqCst), 1, "the wait it replaced ran it");
    }

    fn once_fired_it_is_the_queues_until_it_starts() {
        reset();
        SLOW.start();
        WORK.submit_to(&SLOW, events(), Timeout::Forever).unwrap();
        assert_eq!(WORK.submit(events(), Timeout::Forever), Err(TriggerError::InUse));
        SEMAPHORE.give();
        // Queued on SLOW, which can't run while main is busy.
        assert_eq!(RUNS.load(SeqCst), 0);
        assert!(!WORK.is_waiting());
        assert_eq!(WORK.submit_to(&SLOW, events(), Timeout::Forever), Err(TriggerError::Busy));
        assert_eq!(WORK.submit(events(), Timeout::Forever), Err(TriggerError::InUse));
        until(|| RUNS.load(SeqCst) == 1);
        // Run, so it's free again, on any queue.
        SEMAPHORE.take(Timeout::NoWait).unwrap();
        WORK.submit(events(), Timeout::NoWait).unwrap();
        assert_eq!(RUNS.load(SeqCst), 2);
    }
}

hermes::ktest_main!("triggered_work");
