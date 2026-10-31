//! Waiting for any of several things, with threads. The workers doing the waiting are above main's
//! priority, so they've got as far as they can by the time main goes on, which is what makes these
//! really wait rather than find everything ready at the first look. They wait with no timeout, as a
//! poller looks again when one ends, which would hide a wake that never came.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::{in_interrupt, order, take_order, until};
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::poll::{PollError, PollEvent, PollSignal, PollState, poll};
use hermes::sync::{Event, EventMode, MsgQueue, Queue, Semaphore, Stack};
use hermes::thread::sleep;
use hermes::time::{Timeout, millis_to_ticks, now};

workers!(P5 5, P6 6, P7 7);

const LONG: Timeout = Timeout::Ticks(millis_to_ticks(10_000));

/// Starts a worker that polls for all four, and leaves what the result was in `GOT`.
mod all_four {
    use super::*;
    pub static SEMAPHORE: Semaphore = Semaphore::new(0, 4);
    pub static QUEUE: MsgQueue<u32, 2> = MsgQueue::new();
    pub static EVENT: Event = Event::new();
    pub static SIGNAL: PollSignal = PollSignal::new();
    pub static GOT: AtomicU32 = AtomicU32::new(0);
    pub static BITS: AtomicU32 = AtomicU32::new(0);

    pub fn wait() {
        let mut events = [
            PollEvent::semaphore(&SEMAPHORE),
            PollEvent::queue(&QUEUE),
            PollEvent::event(&EVENT, 0b0110, EventMode::Any),
            PollEvent::signal(&SIGNAL),
        ];
        let ready = poll(&mut events, Timeout::Forever).unwrap();
        assert_eq!(ready, 1);
        let mut got = 0;
        if events[0].state() == PollState::SemaphoreAvailable {
            got = 1;
        }
        if events[1].state() == PollState::QueueHasData {
            got = 2;
        }
        if let PollState::Event(bits) = events[2].state() {
            BITS.store(bits, SeqCst);
            got = 3;
        }
        if let PollState::Signaled(result) = events[3].state() {
            BITS.store(result as u32, SeqCst);
            got = 4;
        }
        GOT.store(got, SeqCst);
    }

    /// Runs the poller, checks it really is waiting, then has `wake` end the wait.
    pub fn through(wake: fn(), expected: u32) {
        GOT.store(0, SeqCst);
        P5.run(wait);
        assert!(!P5.is_finished());
        wake();
        until(|| P5.is_finished());
        assert_eq!(GOT.load(SeqCst), expected);
    }
}

hermes::ktest! {
    fn each_kind_of_object_ends_a_wait_from_a_thread() {
        use all_four::*;
        through(|| SEMAPHORE.give(), 1);
        SEMAPHORE.take(Timeout::NoWait).unwrap();
        through(|| QUEUE.put(1, Timeout::NoWait).unwrap(), 2);
        QUEUE.get(Timeout::NoWait).unwrap();
        through(|| EVENT.post(0b0100), 3);
        assert_eq!(BITS.load(SeqCst), 0b0100);
        EVENT.clear(0b0100);
        through(|| SIGNAL.raise(-5), 4);
        assert_eq!(BITS.load(SeqCst) as i32, -5);
        SIGNAL.reset();
    }
}

hermes::ktest! {
    fn each_kind_of_object_ends_a_wait_from_an_interrupt_handler() {
        use all_four::*;
        through(|| in_interrupt(|| SEMAPHORE.give()), 1);
        SEMAPHORE.take(Timeout::NoWait).unwrap();
        through(|| in_interrupt(|| QUEUE.put(2, Timeout::NoWait).unwrap()), 2);
        QUEUE.get(Timeout::NoWait).unwrap();
        through(|| in_interrupt(|| EVENT.post(0b0010)), 3);
        EVENT.clear(0b0010);
        through(|| in_interrupt(|| SIGNAL.raise(9)), 4);
        SIGNAL.reset();
    }
}

mod ready_already {
    use super::*;
    pub static SEMAPHORE: Semaphore = Semaphore::new(2, 4);
    pub static SEMAPHORE_NONE: Semaphore = Semaphore::new(0, 4);
    pub static QUEUE: Queue<u8, 2> = Queue::new();
    pub static STACK: Stack<u8, 2> = Stack::new();
    pub static EVENT: Event = Event::new();
    pub static SIGNAL: PollSignal = PollSignal::new();
}

hermes::ktest! {
    fn what_is_ready_already_comes_back_at_once_and_nothing_is_taken() {
        use ready_already::*;
        QUEUE.push(1).unwrap();
        STACK.push(2).unwrap();
        EVENT.post(0b11);
        SIGNAL.raise(3);
        let mut events = [
            PollEvent::semaphore(&SEMAPHORE),
            PollEvent::semaphore(&SEMAPHORE_NONE),
            PollEvent::queue(&QUEUE),
            PollEvent::queue(&STACK),
            PollEvent::event(&EVENT, 0b101, EventMode::Any),
            PollEvent::event(&EVENT, 0b101, EventMode::All),
            PollEvent::signal(&SIGNAL),
        ];
        assert_eq!(poll(&mut events, Timeout::NoWait), Ok(5));
        assert_eq!(events[0].state(), PollState::SemaphoreAvailable);
        assert_eq!(events[1].state(), PollState::NotReady);
        assert!(!events[1].is_ready());
        assert_eq!(events[2].state(), PollState::QueueHasData);
        assert_eq!(events[3].state(), PollState::QueueHasData);
        assert_eq!(events[4].state(), PollState::Event(0b001));
        assert_eq!(events[5].state(), PollState::NotReady);
        assert_eq!(events[6].state(), PollState::Signaled(3));
        // All still there.
        assert_eq!(SEMAPHORE.count(), 2);
        assert_eq!(QUEUE.len(), 1);
        assert_eq!(STACK.len(), 1);
        assert_eq!(EVENT.bits(), 0b11);
        assert_eq!(SIGNAL.check(), Some(3));
        // Going round again looks again: a state isn't left over from last time.
        SIGNAL.reset();
        assert_eq!(poll(&mut events[6..], Timeout::NoWait), Err(PollError::WouldBlock));
        assert_eq!(events[6].state(), PollState::NotReady);
    }
}

mod timing_out {
    use super::*;
    pub static SEMAPHORE: Semaphore = Semaphore::new(0, 4);
    pub static SIGNAL: PollSignal = PollSignal::new();
}

hermes::ktest! {
    fn nothing_there_means_a_timeout_and_leaves_nothing_behind() {
        use timing_out::*;
        let mut events = [PollEvent::semaphore(&SEMAPHORE), PollEvent::signal(&SIGNAL)];
        assert_eq!(poll(&mut events, Timeout::NoWait), Err(PollError::WouldBlock));
        let start = now();
        assert_eq!(poll(&mut events, Timeout::from_millis(20)), Err(PollError::TimedOut));
        assert!(now() - start >= millis_to_ticks(20));
        assert_eq!(poll(&mut [], Timeout::NoWait), Err(PollError::NoEvents));
        // If that left the two registrations in the table, then these would soon run out of room.
        for _ in 0..8 {
            assert_eq!(poll(&mut events, Timeout::Ticks(1)), Err(PollError::TimedOut));
        }
        SIGNAL.raise(1);
        assert_eq!(poll(&mut events, Timeout::Forever), Ok(1));
        SIGNAL.reset();
    }
}

mod events {
    use super::*;
    pub static EVENT: Event = Event::new();
    pub static SEEN: AtomicU32 = AtomicU32::new(0);
    pub fn wait_all() {
        let mut events = [PollEvent::event(&EVENT, 0b0011, EventMode::All)];
        assert_eq!(poll(&mut events, Timeout::Forever), Ok(1));
        let PollState::Event(bits) = events[0].state() else {
            panic!("should be an event");
        };
        SEEN.store(bits, SeqCst);
    }
}

hermes::ktest! {
    fn an_event_only_counts_if_its_enough_of_the_mask() {
        use events::*;
        P5.run(wait_all);
        EVENT.post(0b0100);
        EVENT.post(0b0001);
        EVENT.set(0b0010);
        assert!(!P5.is_finished());
        EVENT.set_masked(0b0001, 0b0001);
        until(|| P5.is_finished());
        assert_eq!(SEEN.load(SeqCst), 0b0011);
        assert_eq!(EVENT.bits(), 0b0011);
    }
}

mod all_told {
    use super::*;
    pub static EVENT: Event = Event::new();
    pub fn wait() {
        let mut events = [PollEvent::event(&EVENT, 1, EventMode::Any)];
        assert_eq!(poll(&mut events, Timeout::Forever), Ok(1));
    }
}

hermes::ktest! {
    // Polling takes nothing, so one post is good for all of them.
    fn one_post_tells_everyone_polling_it() {
        use all_told::*;
        P5.run(wait);
        P6.run(wait);
        P7.run(wait);
        assert!(!P5.is_finished() && !P6.is_finished() && !P7.is_finished());
        EVENT.post(1);
        until(|| P5.is_finished() && P6.is_finished() && P7.is_finished());
    }
}

mod consumed {
    use super::*;
    pub static EVENT: Event = Event::new();
    pub static TAKEN: AtomicU32 = AtomicU32::new(0);
    pub static POLLED: AtomicU32 = AtomicU32::new(0);
}

hermes::ktest! {
    // A thread waiting directly gets its turn first, and what it consumes isn't there to be polled.
    fn an_event_consumed_by_a_waiter_doesnt_wake_a_poller() {
        use consumed::*;
        P5.run(|| {
            TAKEN.store(EVENT.take_any(1, LONG).unwrap(), SeqCst);
        });
        P6.run(|| {
            let mut events = [PollEvent::event(&EVENT, 1, EventMode::Any)];
            poll(&mut events, Timeout::Forever).unwrap();
            POLLED.store(1, SeqCst);
        });
        EVENT.post(1);
        assert!(P5.is_finished());
        assert_eq!(TAKEN.load(SeqCst), 1);
        assert_eq!(EVENT.bits(), 0);
        assert!(!P6.is_finished());
        assert_eq!(POLLED.load(SeqCst), 0);
        EVENT.post(1);
        until(|| P6.is_finished());
    }
}

mod direct {
    use super::*;
    pub static SEMAPHORE: Semaphore = Semaphore::new(0, 4);
    pub static QUEUE: MsgQueue<u32, 2> = MsgQueue::new();
    pub static WOKE: AtomicU32 = AtomicU32::new(0);
}

hermes::ktest! {
    fn a_thread_waiting_directly_gets_it_and_the_poller_stays_asleep() {
        use direct::*;
        P5.run(|| {
            SEMAPHORE.take(LONG).unwrap();
            assert_eq!(QUEUE.get(LONG), Ok(7));
        });
        P6.run(|| {
            let mut events = [PollEvent::semaphore(&SEMAPHORE), PollEvent::queue(&QUEUE)];
            assert_eq!(poll(&mut events, Timeout::Forever), Ok(1));
            WOKE.store(1, SeqCst);
        });
        SEMAPHORE.give();
        assert_eq!(SEMAPHORE.count(), 0);
        assert_eq!(WOKE.load(SeqCst), 0);
        QUEUE.put(7, Timeout::NoWait).unwrap();
        assert!(P5.is_finished());
        assert_eq!(QUEUE.len(), 0);
        assert_eq!(WOKE.load(SeqCst), 0);
        assert!(!P6.is_finished());
        // Nobody else is waiting directly now.
        SEMAPHORE.give();
        until(|| P6.is_finished());
        assert_eq!(WOKE.load(SeqCst), 1);
        SEMAPHORE.take(Timeout::NoWait).unwrap();
    }
}

mod several {
    use super::*;
    pub static SEMAPHORE: Semaphore = Semaphore::new(0, 4);

    pub fn poll_then_take(digit: u32) {
        let mut events = [PollEvent::semaphore(&SEMAPHORE)];
        poll(&mut events, Timeout::Forever).unwrap();
        // With nothing there the poll wouldn't have come back, and nobody can have got in between.
        SEMAPHORE.take(Timeout::NoWait).unwrap();
        order(digit);
    }
}

hermes::ktest! {
    fn everyone_polling_is_told_and_the_later_ones_go_back_to_waiting() {
        use several::*;
        take_order();
        P5.run(|| poll_then_take(1));
        P6.run(|| poll_then_take(2));
        P7.run(|| poll_then_take(3));
        SEMAPHORE.give();
        // The most urgent got it, and the rest went back to waiting, with nothing to show for it.
        sleep(20);
        assert_eq!(take_order(), 1);
        assert!(P5.is_finished() && !P6.is_finished() && !P7.is_finished());
        SEMAPHORE.give();
        sleep(20);
        assert_eq!(take_order(), 2);
        assert!(P6.is_finished() && !P7.is_finished());
        SEMAPHORE.give();
        until(|| P7.is_finished());
        assert_eq!(take_order(), 3);
    }
}

mod woken_for_nothing {
    use super::*;
    pub static SEMAPHORE: Semaphore = Semaphore::new(0, 4);
    pub static POLLER_DONE: AtomicU32 = AtomicU32::new(0);
    pub static ROUNDS: AtomicU32 = AtomicU32::new(0);
}

hermes::ktest! {
    // The thread doing this outranks the poller, so what it gives it takes straight back, and the
    // poller only ever wakes to find nothing. It goes on until the deadline it started with: if each
    // wake gave it a new one, this would never end, and if it came back to report, it would say Ok.
    fn a_poller_that_finds_nothing_goes_back_with_the_deadline_it_had() {
        use woken_for_nothing::*;
        P6.run(|| {
            let start = now();
            let mut events = [PollEvent::semaphore(&SEMAPHORE)];
            assert_eq!(poll(&mut events, Timeout::from_millis(100)), Err(PollError::TimedOut));
            let spent = now() - start;
            assert!(spent >= millis_to_ticks(100));
            // Only the simulator's time can be held to this, as a host can stall a QEMU for longer.
            assert!(!hermes_config::ARCH_SIM || spent < millis_to_ticks(150), "{}", spent);
            POLLER_DONE.store(1, SeqCst);
        });
        P5.run(|| {
            while POLLER_DONE.load(SeqCst) == 0 {
                SEMAPHORE.give();
                SEMAPHORE.take(Timeout::NoWait).unwrap();
                ROUNDS.fetch_add(1, SeqCst);
                sleep(5);
            }
        });
        until(|| P5.is_finished() && P6.is_finished());
        assert!(ROUNDS.load(SeqCst) >= 2);
    }
}

mod capacity {
    use super::*;
    pub static A: Semaphore = Semaphore::new(0, 1);
    pub static B: Semaphore = Semaphore::new(0, 1);
    pub static C: Semaphore = Semaphore::new(0, 1);
    pub static D: Semaphore = Semaphore::new(0, 1);
}

hermes::ktest! {
    fn too_much_at_once_is_an_error_and_changes_nothing() {
        use capacity::*;
        // The table has six, so one thread can have four, and that leaves two.
        P5.run(|| {
            let mut events = [
                PollEvent::semaphore(&A),
                PollEvent::semaphore(&B),
                PollEvent::semaphore(&C),
                PollEvent::semaphore(&D),
            ];
            poll(&mut events, Timeout::Forever).unwrap();
        });
        assert!(!P5.is_finished());
        let mut three = [PollEvent::semaphore(&A), PollEvent::semaphore(&B), PollEvent::semaphore(&C)];
        // Looking is fine. Only waiting needs room.
        assert_eq!(poll(&mut three, Timeout::NoWait), Err(PollError::WouldBlock));
        assert_eq!(poll(&mut three, LONG), Err(PollError::TooMany));
        let mut two = [PollEvent::semaphore(&A), PollEvent::semaphore(&D)];
        assert_eq!(poll(&mut two, Timeout::Ticks(1)), Err(PollError::TimedOut));
        B.give();
        until(|| P5.is_finished());
        B.take(Timeout::NoWait).unwrap();
        // All its room is back.
        let mut six = [
            PollEvent::semaphore(&A),
            PollEvent::semaphore(&B),
            PollEvent::semaphore(&C),
            PollEvent::semaphore(&D),
            PollEvent::semaphore(&A),
            PollEvent::semaphore(&B),
        ];
        assert_eq!(poll(&mut six, Timeout::Ticks(1)), Err(PollError::TimedOut));
    }
}

hermes::ktest! {
    fn a_handler_can_look_without_waiting() {
        use timing_out::*;
        in_interrupt(|| {
            let mut events = [PollEvent::semaphore(&SEMAPHORE)];
            assert_eq!(poll(&mut events, Timeout::NoWait), Err(PollError::WouldBlock));
        });
    }
}

mod stress {
    use super::*;
    pub static SEMAPHORE: Semaphore = Semaphore::new(0, 1000);
    pub static SIGNAL: PollSignal = PollSignal::new();
    pub static TAKEN: AtomicU32 = AtomicU32::new(0);
    pub static GIVEN: AtomicU32 = AtomicU32::new(0);
}

hermes::ktest! {
    // Two threads polling and taking, and an interrupt giving: every unit ends up taken, however the
    // races go, and nobody is left waiting while one's there.
    fn nothing_given_is_ever_missed() {
        use stress::*;
        fn taker() {
            let mut events = [PollEvent::signal(&SIGNAL), PollEvent::semaphore(&SEMAPHORE)];
            loop {
                poll(&mut events, Timeout::Forever).unwrap();
                if SEMAPHORE.take(Timeout::NoWait).is_ok() {
                    TAKEN.fetch_add(1, SeqCst);
                } else if events[0].is_ready() {
                    return;
                }
            }
        }
        P5.run(taker);
        P6.run(taker);
        for round in 0..200 {
            in_interrupt(|| {
                SEMAPHORE.give();
                GIVEN.fetch_add(1, SeqCst);
            });
            if round % 16 == 0 {
                sleep(1);
            }
        }
        until(|| TAKEN.load(SeqCst) == 200);
        SIGNAL.raise(0);
        until(|| P5.is_finished() && P6.is_finished());
        assert_eq!(GIVEN.load(SeqCst), 200);
        assert_eq!(SEMAPHORE.count(), 0);
    }
}

hermes::ktest_main!("poll");
