//! Polling with no threads: main waits for an interrupt to make something ready.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::irq;
use hermes::poll::{PollError, PollEvent, PollSignal, PollState, poll};
use hermes::sync::{Event, EventMode, MsgQueue, Semaphore};
use hermes::time::{Timeout, millis_to_ticks, now};
use hermes::workq::{DelayableWork, run_pending};

static SEMAPHORE: Semaphore = Semaphore::new(0, 4);
static QUEUE: MsgQueue<u32, 2> = MsgQueue::new();
static EVENT: Event = Event::new();
static SIGNAL: PollSignal = PollSignal::new();
static HANDLER: AtomicUsize = AtomicUsize::new(0);
static DUE: AtomicU32 = AtomicU32::new(0);

fn nothing() {}

static WAKE_UP: DelayableWork = DelayableWork::new(nothing);

fn run_handler_when_due() {
    if now() as u32 >= DUE.load(SeqCst) && HANDLER.load(SeqCst) != 0 {
        // SAFETY: `while_waiting` put a `fn()` there.
        let handler: fn() = unsafe { core::mem::transmute(HANDLER.swap(0, SeqCst)) };
        handler();
    }
}

/// Polls with `handler` running in an interrupt during the wait. Raised first, it would be over
/// before the wait began and prove nothing, so it takes a timer to arrive during it, and a timeout on
/// the poll would replace the alarm: a wait that's never ended hangs, and that's the failure.
fn poll_while(handler: fn(), events: &mut [PollEvent]) -> Result<usize, PollError> {
    assert_eq!(poll(events, Timeout::NoWait), Err(PollError::WouldBlock));
    let start = now();
    DUE.store((start + millis_to_ticks(2)) as u32, SeqCst);
    HANDLER.store(handler as usize, SeqCst);
    irq::set_test_hook(Some(run_handler_when_due));
    WAKE_UP.schedule(2);
    let result = poll(events, Timeout::Forever);
    irq::set_test_hook(None);
    assert!(now() - start >= millis_to_ticks(2), "it didn't wait");
    assert_eq!(HANDLER.load(SeqCst), 0, "it ended before the interrupt came");
    run_pending();
    result
}

fn events() -> [PollEvent; 4] {
    [
        PollEvent::semaphore(&SEMAPHORE),
        PollEvent::queue(&QUEUE),
        PollEvent::event(&EVENT, 0b10, EventMode::All),
        PollEvent::signal(&SIGNAL),
    ]
}

hermes::ktest! {
    fn looks_and_times_out() {
        let mut events = events();
        assert_eq!(poll(&mut events, Timeout::NoWait), Err(PollError::WouldBlock));
        let start = now();
        assert_eq!(poll(&mut events, Timeout::from_millis(20)), Err(PollError::TimedOut));
        assert!(now() - start >= millis_to_ticks(20));
        assert_eq!(poll(&mut [], Timeout::NoWait), Err(PollError::NoEvents));
    }
}

hermes::ktest! {
    fn an_interrupt_ends_each_wait() {
        let mut events = events();
        assert_eq!(poll_while(|| SEMAPHORE.give(), &mut events), Ok(1));
        assert_eq!(events[0].state(), PollState::SemaphoreAvailable);
        assert_eq!(SEMAPHORE.count(), 1);
        SEMAPHORE.take(Timeout::NoWait).unwrap();

        assert_eq!(poll_while(|| QUEUE.put(1, Timeout::NoWait).unwrap(), &mut events), Ok(1));
        assert_eq!(events[1].state(), PollState::QueueHasData);
        QUEUE.get(Timeout::NoWait).unwrap();

        assert_eq!(poll_while(|| EVENT.post(0b110), &mut events), Ok(1));
        assert_eq!(events[2].state(), PollState::Event(0b10));
        EVENT.clear(u32::MAX);

        assert_eq!(poll_while(|| SIGNAL.raise(4), &mut events), Ok(1));
        assert_eq!(events[3].state(), PollState::Signaled(4));
        SIGNAL.reset();
    }
}

hermes::ktest_main!("poll_single");
