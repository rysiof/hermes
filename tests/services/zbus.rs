//! zbus channels and their observers, between threads and interrupt handlers.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::{in_interrupt, order, take_order, until};
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::irq;
use hermes::sync::{MsgQueue, WaitError};
use hermes::thread::{current_priority, sleep};
use hermes::time::{Timeout, millis_to_ticks, now};
use hermes::zbus::{ChannelRef, Listener, MsgSubscriber, Subscriber, ZbusError};

workers!(P5 5, P6 6, P7 7, P20 20);

const SHORT: Timeout = Timeout::Ticks(millis_to_ticks(20));
const LONG: Timeout = Timeout::Ticks(millis_to_ticks(10_000));

fn listener_1(_: ChannelRef, _: &u32) {
    order(1);
}

fn listener_2(_: ChannelRef, _: &u32) {
    order(2);
}

static SEEN: AtomicU32 = AtomicU32::new(0);

fn listener_keeps(_: ChannelRef, message: &u32) {
    SEEN.store(*message, SeqCst);
}

// Every kind of observer, in a mixed order, as the declaration is what decides it. The subscribers'
// threads are more urgent than the publisher, so they run as soon as they're told.
mod declared_order {
    use super::*;
    pub static FIRST: Listener<u32> = Listener::new(listener_1);
    pub static SUBSCRIBER: Subscriber<2> = Subscriber::new();
    pub static SECOND: Listener<u32> = Listener::new(listener_2);
    pub static COPIES: MsgSubscriber<u32, 2> = MsgSubscriber::new();
    hermes::zbus_chan!(pub CHANNEL: u32 = 0, observers = [&FIRST, &SUBSCRIBER, &SECOND, &COPIES]);
}

hermes::ktest! {
    fn observers_run_in_declared_order() {
        use declared_order::*;
        take_order();
        P5.run(|| {
            let channel = SUBSCRIBER.wait(LONG).unwrap();
            assert!(CHANNEL.is(channel));
            order(3);
        });
        P6.run(|| {
            let (channel, message) = COPIES.wait(LONG).unwrap();
            assert!(CHANNEL.is(channel));
            assert_eq!(message, 7);
            order(4);
        });
        CHANNEL.publish(&7, LONG).unwrap();
        // Listener, subscriber's thread, listener, message subscriber's thread, each at its place in
        // the walk. All that happened within the publish.
        assert_eq!(take_order(), 1324);
        assert_eq!(CHANNEL.read(LONG), Ok(7));
        assert_eq!(CHANNEL.published(), 1);
    }
}

mod publisher_context {
    use super::*;
    pub static IN_HANDLER: AtomicU32 = AtomicU32::new(0);
    pub static RAN_ON: AtomicUsize = AtomicUsize::new(0);
    fn note(channel: ChannelRef, message: &u32) {
        assert_eq!(channel.name(), "CHANNEL");
        IN_HANDLER.store(irq::in_isr() as u32, SeqCst);
        RAN_ON.store(hermes::thread::current().index() + 1, SeqCst);
        SEEN.store(*message, SeqCst);
    }
    pub static LISTENER: Listener<u32> = Listener::new(note);
    hermes::zbus_chan!(pub CHANNEL: u32 = 0, observers = [&LISTENER]);
}

hermes::ktest! {
    fn listeners_run_on_the_publishers_thread_before_it_returns() {
        use publisher_context::*;
        CHANNEL.publish(&11, LONG).unwrap();
        assert_eq!(SEEN.load(SeqCst), 11);
        assert_eq!(IN_HANDLER.load(SeqCst), 0);
        assert_eq!(RAN_ON.load(SeqCst), hermes::thread::current().index() + 1);
        P5.run(|| {
            CHANNEL.publish(&12, LONG).unwrap();
            assert_eq!(RAN_ON.load(SeqCst), hermes::thread::current().index() + 1);
        });
        P5.join();
        assert_ne!(RAN_ON.load(SeqCst), hermes::thread::current().index() + 1);
    }
}

hermes::ktest! {
    fn a_listener_runs_in_the_handler_that_published() {
        use publisher_context::*;
        in_interrupt(|| CHANNEL.publish(&13, Timeout::Forever).unwrap());
        assert_eq!(SEEN.load(SeqCst), 13);
        assert_eq!(IN_HANDLER.load(SeqCst), 1);
        assert_eq!(CHANNEL.read(LONG), Ok(13));
    }
}

fn below_ten(message: &u32) -> bool {
    *message < 10
}

mod validated {
    use super::*;
    pub static COUNT: AtomicU32 = AtomicU32::new(0);
    fn count(_: ChannelRef, _: &u32) {
        COUNT.fetch_add(1, SeqCst);
    }
    pub static LISTENER: Listener<u32> = Listener::new(count);
    hermes::zbus_chan!(pub CHANNEL: u32 = 3, validator = below_ten, observers = [&LISTENER]);
}

hermes::ktest! {
    fn a_validator_keeps_a_message_out() {
        use validated::*;
        assert_eq!(CHANNEL.read(LONG), Ok(3));
        assert_eq!(CHANNEL.publish(&10, LONG), Err(ZbusError::Invalid));
        assert_eq!(CHANNEL.read(LONG), Ok(3));
        assert_eq!(COUNT.load(SeqCst), 0);
        assert_eq!(CHANNEL.published(), 0);
        assert_eq!(CHANNEL.publish(&9, LONG), Ok(()));
        assert_eq!(CHANNEL.read(LONG), Ok(9));
        assert_eq!(COUNT.load(SeqCst), 1);
    }
}

mod locked {
    use super::*;
    hermes::zbus_chan!(pub READ: u32 = 5);
    hermes::zbus_chan!(pub PUBLISH: u32 = 5);
    hermes::zbus_chan!(pub HANDLER: u32 = 5);
}

hermes::ktest! {
    fn a_read_waits_for_a_claim_and_can_time_out() {
        use locked::*;
        let claim = READ.claim(LONG).unwrap();
        // This is another thread, so it has to wait: nothing here finds the channel free.
        P20.run(|| {
            assert_eq!(READ.read(Timeout::NoWait), Err(ZbusError::Busy));
            let start = now();
            assert_eq!(READ.read(SHORT), Err(ZbusError::TimedOut));
            assert!(now() - start >= millis_to_ticks(20));
            assert_eq!(READ.read(LONG), Ok(6));
        });
        // Long enough to get through that timeout, and carry on waiting.
        sleep(100);
        assert!(!P20.is_finished());
        let mut claim = claim;
        *claim = 6;
        drop(claim);
        P20.join();
    }
}

hermes::ktest! {
    fn a_publish_waits_for_a_claim_and_can_time_out() {
        use locked::*;
        let claim = PUBLISH.claim(LONG).unwrap();
        P5.run(|| {
            assert_eq!(PUBLISH.publish(&1, Timeout::NoWait), Err(ZbusError::Busy));
            let start = now();
            assert_eq!(PUBLISH.publish(&2, SHORT), Err(ZbusError::TimedOut));
            assert!(now() - start >= millis_to_ticks(20));
            PUBLISH.publish(&3, Timeout::Forever).unwrap();
        });
        // It's blocked on the last of those, as it's more urgent than this and is still there.
        sleep(50);
        assert!(!P5.is_finished());
        assert_eq!(*claim, 5);
        drop(claim);
        // Less urgent now than the publisher, which gets it the moment it's released.
        assert!(P5.is_finished());
        assert_eq!(PUBLISH.read(LONG), Ok(3));
    }
}

hermes::ktest! {
    fn a_handler_is_told_the_channel_is_busy() {
        use locked::*;
        let claim = HANDLER.claim(LONG).unwrap();
        in_interrupt(|| {
            assert_eq!(HANDLER.publish(&8, Timeout::Forever), Err(ZbusError::Busy));
            assert_eq!(HANDLER.read(Timeout::Forever), Err(ZbusError::Busy));
        });
        assert_eq!(*claim, 5);
        drop(claim);
        in_interrupt(|| {
            HANDLER.publish(&8, Timeout::NoWait).unwrap();
            assert_eq!(HANDLER.read(Timeout::NoWait), Ok(8));
            // What a handler has it can use, and it has to let it go.
            let mut claim = HANDLER.claim(Timeout::NoWait).unwrap();
            *claim = 9;
            assert_eq!(HANDLER.read(Timeout::NoWait), Err(ZbusError::Busy));
            drop(claim);
            assert_eq!(HANDLER.read(Timeout::NoWait), Ok(9));
        });
        assert_eq!(HANDLER.read(Timeout::NoWait), Ok(9));
    }
}

mod boosted {
    use super::*;
    hermes::zbus_chan!(pub CHANNEL: u32 = 0);
    pub static HOLDER_PRIORITY: AtomicU32 = AtomicU32::new(0);
    pub static LET_GO: AtomicU32 = AtomicU32::new(0);
    pub static RESTORED: AtomicU32 = AtomicU32::new(0);
}

hermes::ktest! {
    fn a_waiter_lends_its_priority_to_the_holder() {
        use boosted::*;
        P20.run(|| {
            let claim = CHANNEL.claim(LONG).unwrap();
            HOLDER_PRIORITY.store(current_priority() as u32, SeqCst);
            while LET_GO.load(SeqCst) == 0 {
                HOLDER_PRIORITY.store(current_priority() as u32, SeqCst);
                sleep(1);
            }
            drop(claim);
            RESTORED.store(current_priority() as u32, SeqCst);
        });
        until(|| HOLDER_PRIORITY.load(SeqCst) == 20);
        P5.run(|| {
            CHANNEL.read(LONG).unwrap();
        });
        until(|| HOLDER_PRIORITY.load(SeqCst) == 5);
        LET_GO.store(1, SeqCst);
        P20.join();
        P5.join();
        assert_eq!(RESTORED.load(SeqCst), 20);
    }
}

// The subscribers below belong to threads that haven't started, so their queues fill up.
mod full_queues {
    use super::*;
    pub static FULL: Subscriber<1> = Subscriber::new();
    pub static AFTER: Listener<u32> = Listener::new(listener_keeps);
    pub static NEXT: MsgSubscriber<u32, 1> = MsgSubscriber::new();
    hermes::zbus_chan!(pub CHANNEL: u32 = 0, observers = [&FULL, &AFTER, &NEXT]);

    pub static WAITS: Subscriber<1> = Subscriber::new();
    hermes::zbus_chan!(pub WAITING: u32 = 0, observers = [&WAITS]);
}

hermes::ktest! {
    fn an_observer_with_no_room_misses_it_and_the_rest_are_told() {
        use full_queues::*;
        CHANNEL.publish(&1, Timeout::NoWait).unwrap();
        assert_eq!(FULL.wait(Timeout::NoWait).unwrap(), CHANNEL.id());
        assert_eq!(NEXT.wait(Timeout::NoWait).unwrap().1, 1);
        CHANNEL.publish(&2, Timeout::NoWait).unwrap();
        // Both have what they had, and the listener doesn't care.
        let start = now();
        assert_eq!(CHANNEL.publish(&3, SHORT), Err(ZbusError::Missed(2)));
        // The wait for the first used up the timeout, and the second got no more of it.
        let spent = now() - start;
        assert!(spent >= millis_to_ticks(20));
        // Only the simulator's time can be held to this, as a host can stall a QEMU for longer.
        assert!(!hermes_config::ARCH_SIM || spent < millis_to_ticks(30), "waited for each in turn: {}", spent);
        // The message went out anyway.
        assert_eq!(SEEN.load(SeqCst), 3);
        assert_eq!(CHANNEL.read(LONG), Ok(3));
        // What's queued is the copy from then.
        assert_eq!(NEXT.wait(Timeout::NoWait).unwrap().1, 2);
        assert_eq!(FULL.wait(Timeout::NoWait).unwrap(), CHANNEL.id());
        assert_eq!(NEXT.wait(Timeout::NoWait).map(|m| m.1), Err(WaitError::WouldBlock));
    }
}

hermes::ktest! {
    fn a_handler_doesnt_wait_for_room() {
        use full_queues::*;
        in_interrupt(|| {
            assert_eq!(WAITING.publish(&1, Timeout::Forever), Ok(()));
            // It can't block, whatever it asks for.
            assert_eq!(WAITING.publish(&2, Timeout::Forever), Err(ZbusError::Missed(1)));
        });
        assert_eq!(WAITING.read(LONG), Ok(2));
        WAITS.wait(Timeout::NoWait).unwrap();
    }
}

hermes::ktest! {
    fn a_publisher_waits_for_room_until_a_subscriber_makes_it() {
        use full_queues::*;
        WAITING.publish(&1, Timeout::NoWait).unwrap();
        P5.run(|| WAITING.publish(&2, Timeout::Forever).unwrap());
        // It's more urgent, so it has got as far as it can.
        sleep(20);
        assert!(!P5.is_finished());
        assert_eq!(WAITING.read(Timeout::NoWait), Err(ZbusError::Busy));
        WAITS.wait(Timeout::NoWait).unwrap();
        assert!(P5.is_finished());
        assert_eq!(WAITS.wait(Timeout::NoWait).unwrap(), WAITING.id());
        assert_eq!(WAITING.read(Timeout::NoWait), Ok(2));
    }
}

mod copies {
    use super::*;
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Either {
        Number(u32),
        Pair(u8, u8),
    }
    impl From<u32> for Either {
        fn from(value: u32) -> Self {
            Self::Number(value)
        }
    }
    impl From<(u8, u8)> for Either {
        fn from(value: (u8, u8)) -> Self {
            Self::Pair(value.0, value.1)
        }
    }
    pub static BOTH: MsgSubscriber<Either, 4> = MsgSubscriber::new();
    pub static OTHER: MsgSubscriber<Either, 4> = MsgSubscriber::new();
    pub static TOLD: Subscriber<4> = Subscriber::new();
    hermes::zbus_chan!(pub NUMBERS: u32 = 0, observers = [&BOTH, &TOLD, &OTHER]);
    hermes::zbus_chan!(pub PAIRS: (u8, u8) = (0, 0), observers = [&BOTH, &TOLD]);
}

hermes::ktest! {
    fn message_subscribers_keep_copies_and_subscribers_are_told_which() {
        use copies::*;
        NUMBERS.publish(&1, LONG).unwrap();
        PAIRS.publish(&(2, 3), LONG).unwrap();
        NUMBERS.publish(&4, LONG).unwrap();
        // Each copy is as it was when published, though the channel has moved on.
        assert_eq!(BOTH.wait(Timeout::NoWait).unwrap(), (NUMBERS.id(), Either::Number(1)));
        assert_eq!(BOTH.wait(Timeout::NoWait).unwrap(), (PAIRS.id(), Either::Pair(2, 3)));
        assert_eq!(BOTH.wait(Timeout::NoWait).unwrap(), (NUMBERS.id(), Either::Number(4)));
        assert!(BOTH.wait(Timeout::NoWait).is_err());
        // Another subscriber has copies of its own, of what it asked for.
        assert_eq!(OTHER.wait(Timeout::NoWait).unwrap().1, Either::Number(1));
        assert_eq!(OTHER.wait(Timeout::NoWait).unwrap().1, Either::Number(4));
        assert!(OTHER.wait(Timeout::NoWait).is_err());
        // A plain subscriber can only look at what's there now.
        assert_eq!(TOLD.wait(Timeout::NoWait).unwrap(), NUMBERS.id());
        assert_eq!(TOLD.wait(Timeout::NoWait).unwrap(), PAIRS.id());
        assert_eq!(TOLD.wait(Timeout::NoWait).unwrap(), NUMBERS.id());
        assert_eq!(NUMBERS.read(LONG), Ok(4));
        assert!(TOLD.wait(Timeout::NoWait).is_err());
    }
}

mod from_handler {
    use super::*;
    pub static TOLD: Subscriber<2> = Subscriber::new();
    pub static COPIES: MsgSubscriber<u32, 2> = MsgSubscriber::new();
    hermes::zbus_chan!(pub CHANNEL: u32 = 0, observers = [&TOLD, &COPIES]);
    pub static WOKEN: AtomicU32 = AtomicU32::new(0);
}

hermes::ktest! {
    fn a_handler_wakes_subscribers_that_are_really_waiting() {
        use from_handler::*;
        P5.run(|| {
            assert_eq!(TOLD.wait(LONG).unwrap(), CHANNEL.id());
            assert_eq!(CHANNEL.read(LONG), Ok(21));
            WOKEN.fetch_add(1, SeqCst);
        });
        P6.run(|| {
            assert_eq!(COPIES.wait(LONG).unwrap().1, 21);
            WOKEN.fetch_add(1, SeqCst);
        });
        // Both have got as far as waiting, being above main. The message only exists from here.
        assert!(!P5.is_finished() && !P6.is_finished());
        assert_eq!(WOKEN.load(SeqCst), 0);
        in_interrupt(|| CHANNEL.publish(&21, Timeout::Forever).unwrap());
        until(|| P5.is_finished() && P6.is_finished());
        assert_eq!(WOKEN.load(SeqCst), 2);
    }
}

mod timeouts {
    use super::*;
    pub static TOLD: Subscriber<1> = Subscriber::new();
    pub static COPIES: MsgSubscriber<u32, 1> = MsgSubscriber::new();
}

hermes::ktest! {
    fn waiting_for_nothing_times_out() {
        use timeouts::*;
        let start = now();
        assert!(matches!(TOLD.wait(SHORT), Err(WaitError::TimedOut)));
        assert!(now() - start >= millis_to_ticks(20));
        let start = now();
        assert!(matches!(COPIES.wait(SHORT), Err(WaitError::TimedOut)));
        assert!(now() - start >= millis_to_ticks(20));
        assert!(matches!(TOLD.wait(Timeout::NoWait), Err(WaitError::WouldBlock)));
    }
}

mod runtime {
    use super::*;
    pub static DECLARED: Listener<u32> = Listener::new(listener_1);
    pub static ADDED_FIRST: Listener<u32> = Listener::new(listener_2);
    fn three(_: ChannelRef, _: &u32) {
        order(3);
    }
    pub static ADDED_SECOND: Listener<u32> = Listener::new(three);
    pub static SPARE: Subscriber<1> = Subscriber::new();
    hermes::zbus_chan!(pub CHANNEL: u32 = 0, observers = [&DECLARED], runtime = 2);
}

hermes::ktest! {
    fn observers_added_later_come_after_and_can_go() {
        use runtime::*;
        take_order();
        CHANNEL.publish(&1, LONG).unwrap();
        assert_eq!(take_order(), 1);
        CHANNEL.add_observer(&ADDED_SECOND, LONG).unwrap();
        CHANNEL.add_observer(&ADDED_FIRST, LONG).unwrap();
        CHANNEL.publish(&2, LONG).unwrap();
        assert_eq!(take_order(), 132);
        assert_eq!(CHANNEL.add_observer(&ADDED_FIRST, LONG), Err(ZbusError::AlreadyThere));
        assert_eq!(CHANNEL.add_observer(&DECLARED, LONG), Err(ZbusError::AlreadyThere));
        assert_eq!(CHANNEL.add_observer(&SPARE, LONG), Err(ZbusError::NoRoom));
        assert_eq!(CHANNEL.remove_observer(&DECLARED, LONG), Err(ZbusError::NotThere));
        CHANNEL.remove_observer(&ADDED_SECOND, LONG).unwrap();
        CHANNEL.publish(&3, LONG).unwrap();
        assert_eq!(take_order(), 12);
        CHANNEL.remove_observer(&ADDED_FIRST, LONG).unwrap();
        assert_eq!(CHANNEL.remove_observer(&ADDED_FIRST, LONG), Err(ZbusError::NotThere));
        CHANNEL.publish(&4, LONG).unwrap();
        assert_eq!(take_order(), 1);
    }
}

mod switches {
    use super::*;
    pub static A: Listener<u32> = Listener::new(listener_1);
    pub static B: Listener<u32> = Listener::new(listener_2);
    pub static TOLD: Subscriber<1> = Subscriber::new();
    pub static COPIES: MsgSubscriber<u32, 1> = MsgSubscriber::new();
    hermes::zbus_chan!(pub ONE: u32 = 0, observers = [&A, &B, &TOLD, &COPIES]);
    hermes::zbus_chan!(pub TWO: u32 = 0, observers = [&A]);
}

hermes::ktest! {
    fn observers_can_be_switched_off_everywhere_or_for_a_channel() {
        use switches::*;
        take_order();
        A.set_enabled(false);
        TOLD.set_enabled(false);
        COPIES.set_enabled(false);
        ONE.publish(&1, Timeout::NoWait).unwrap();
        TWO.publish(&1, Timeout::NoWait).unwrap();
        assert_eq!(take_order(), 2);
        assert!(TOLD.wait(Timeout::NoWait).is_err());
        assert!(COPIES.wait(Timeout::NoWait).is_err());
        A.set_enabled(true);
        TOLD.set_enabled(true);
        COPIES.set_enabled(true);
        assert!(ONE.set_masked(&A, true));
        ONE.publish(&2, Timeout::NoWait).unwrap();
        TWO.publish(&2, Timeout::NoWait).unwrap();
        assert_eq!(take_order(), 21);
        assert_eq!(TOLD.wait(Timeout::NoWait).unwrap(), ONE.id());
        assert_eq!(COPIES.wait(Timeout::NoWait).unwrap().1, 2);
        assert!(ONE.set_masked(&A, false));
        assert!(!TWO.set_masked(&B, true));
        ONE.publish(&3, Timeout::NoWait).unwrap();
        assert_eq!(take_order(), 12);
    }
}

mod reentrant {
    use super::*;
    pub static RESULT: AtomicU32 = AtomicU32::new(0);
    fn publish_again(channel: ChannelRef, _: &u32) {
        assert!(CHANNEL.is(channel));
        let same = CHANNEL.publish(&2, LONG);
        let read = CHANNEL.read(LONG);
        let other = OTHER.publish(&3, LONG);
        let fine = same == Err(ZbusError::Reentrant) && read == Err(ZbusError::Reentrant) && other == Ok(());
        RESULT.store(if fine { 1 } else { 2 }, SeqCst);
    }
    pub static LISTENER: Listener<u32> = Listener::new(publish_again);
    hermes::zbus_chan!(pub CHANNEL: u32 = 0, observers = [&LISTENER]);
    hermes::zbus_chan!(pub OTHER: u32 = 0);
}

hermes::ktest! {
    fn a_listener_cant_use_its_own_channel_but_can_use_another() {
        use reentrant::*;
        CHANNEL.publish(&1, LONG).unwrap();
        assert_eq!(RESULT.load(SeqCst), 1);
        assert_eq!(CHANNEL.read(LONG), Ok(1));
        assert_eq!(OTHER.read(LONG), Ok(3));
    }
}

mod claims {
    use super::*;
    pub static LISTENER: Listener<u32> = Listener::new(listener_keeps);
    hermes::zbus_chan!(pub CHANNEL: u32 = 1, observers = [&LISTENER]);
}

hermes::ktest! {
    fn a_claim_tells_nobody_unless_asked_and_notify_tells_again() {
        use claims::*;
        SEEN.store(0, SeqCst);
        let mut claim = CHANNEL.claim(LONG).unwrap();
        *claim += 1;
        assert_eq!(*claim, 2);
        drop(claim);
        assert_eq!(SEEN.load(SeqCst), 0);
        assert_eq!(CHANNEL.read(LONG), Ok(2));

        let mut claim = CHANNEL.claim(LONG).unwrap();
        *claim += 1;
        claim.notify(LONG).unwrap();
        assert_eq!(SEEN.load(SeqCst), 3);
        // It let go.
        assert_eq!(CHANNEL.read(Timeout::NoWait), Ok(3));

        SEEN.store(0, SeqCst);
        CHANNEL.notify(LONG).unwrap();
        assert_eq!(SEEN.load(SeqCst), 3);
    }
}

mod as_queue {
    use super::*;
    pub static QUEUE: MsgQueue<u32, 2> = MsgQueue::new();
    hermes::zbus_chan!(pub CHANNEL: u32 = 0, observers = [&QUEUE]);
}

hermes::ktest! {
    fn a_plain_queue_can_observe() {
        use as_queue::*;
        CHANNEL.publish(&31, LONG).unwrap();
        CHANNEL.publish(&32, LONG).unwrap();
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(31));
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(32));
    }
}

mod stress {
    use super::*;
    pub static TOTAL: AtomicU32 = AtomicU32::new(0);
    fn add(_: ChannelRef, message: &u32) {
        TOTAL.fetch_add(*message, SeqCst);
    }
    pub static SUM: Listener<u32> = Listener::new(add);
    hermes::zbus_chan!(pub CHANNEL: u32 = 0, observers = [&SUM]);
    pub static IN_HANDLERS: AtomicU32 = AtomicU32::new(0);
    pub static BUSY: AtomicU32 = AtomicU32::new(0);
}

hermes::ktest! {
    // Threads and a handler all publishing at once: nobody's message is lost or told twice, and the
    // only thing a handler can be told is that a thread has it.
    fn publishers_at_every_level_add_up() {
        use stress::*;
        fn publish_a_lot() {
            for _ in 0..200 {
                CHANNEL.publish(&1, LONG).unwrap();
                if hermes::time::now().is_multiple_of(3) {
                    hermes::thread::yield_now();
                }
            }
        }
        fn on_interrupt() {
            match CHANNEL.publish(&1, Timeout::NoWait) {
                Ok(()) => {
                    IN_HANDLERS.fetch_add(1, SeqCst);
                }
                Err(ZbusError::Busy) => {
                    BUSY.fetch_add(1, SeqCst);
                }
                Err(other) => panic!("{:?}", other),
            }
        }
        irq::connect(irq::SOFT_LINE, 1, on_interrupt).unwrap();
        P20.run(publish_a_lot);
        P7.run(publish_a_lot);
        P6.run(|| {
            for _ in 0..100 {
                irq::raise_soft();
                sleep(1);
            }
        });
        until(|| P20.is_finished() && P7.is_finished() && P6.is_finished());
        irq::disconnect(irq::SOFT_LINE);
        let handlers = IN_HANDLERS.load(SeqCst);
        assert_eq!(handlers + BUSY.load(SeqCst), 100);
        assert_eq!(TOTAL.load(SeqCst), 400 + handlers);
        assert_eq!(CHANNEL.published(), 400 + handlers);
    }
}

hermes::ktest_main!("zbus");
