//! Both sides of a mailbox exchange, each arriving first, with threads really blocked. Workers above main's
//! priority run the moment they can, so what's happened by the time main gets back is certain.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::{order, take_order};
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::sync::{Mailbox, MailboxFull, Semaphore, WaitError};
use hermes::thread::current;
use hermes::time::Timeout;

workers!(P5 5, P6 6);

static SIZE: AtomicU32 = AtomicU32::new(0);
static INFO: AtomicU32 = AtomicU32::new(0);
static STAGE: AtomicU32 = AtomicU32::new(0);

fn reset() {
    SIZE.store(0, SeqCst);
    INFO.store(0, SeqCst);
    STAGE.store(0, SeqCst);
}

hermes::ktest! {
    fn a_sender_that_arrives_first_waits_until_it_has_been_taken() {
        static BOX: Mailbox<0> = Mailbox::new();
        reset();
        P5.run(|| {
            STAGE.store(1, SeqCst);
            let sent = BOX.send(111, b"hello", None, Timeout::Forever).unwrap();
            SIZE.store(sent.size as u32, SeqCst);
            INFO.store(sent.info, SeqCst);
            STAGE.store(2, SeqCst);
        });
        assert_eq!(STAGE.load(SeqCst), 1, "still waiting");
        let mut buffer = [0; 8];
        let got = BOX.recv(None, &mut buffer, 222, Timeout::NoWait).unwrap();
        assert_eq!(&buffer[..got.copied], b"hello");
        assert_eq!(got.envelope.size, 5);
        assert_eq!(got.envelope.info, 111);
        assert_eq!(Some(got.envelope.sender), P5.thread.id());
        assert_eq!(STAGE.load(SeqCst), 2, "it ran as soon as it was let go");
        assert_eq!((SIZE.load(SeqCst), INFO.load(SeqCst)), (5, 222));
        P5.join();
    }

    fn a_receiver_that_arrives_first_gets_it_in_its_own_buffer() {
        static BOX: Mailbox<0> = Mailbox::new();
        reset();
        P5.run(|| {
            let mut buffer = [0; 8];
            let got = BOX.recv(None, &mut buffer, 222, Timeout::Forever).unwrap();
            assert_eq!(&buffer[..got.copied], b"abc");
            INFO.store(got.envelope.info, SeqCst);
            STAGE.store(1, SeqCst);
        });
        assert_eq!(STAGE.load(SeqCst), 0);
        let sent = BOX.send(111, b"abc", None, Timeout::NoWait).unwrap();
        assert_eq!((sent.size, sent.info), (3, 222));
        assert_eq!(Some(sent.receiver), P5.thread.id());
        assert_eq!((STAGE.load(SeqCst), INFO.load(SeqCst)), (1, 111));
        P5.join();
    }

    fn what_does_not_fit_is_lost_and_both_sides_can_tell() {
        static BOX: Mailbox<0> = Mailbox::new();
        reset();
        P5.run(|| {
            let sent = BOX.send(0, b"0123456789", None, Timeout::Forever).unwrap();
            SIZE.store(sent.size as u32, SeqCst);
        });
        let mut buffer = [0xee; 6];
        let got = BOX.recv(None, &mut buffer[..4], 0, Timeout::NoWait).unwrap();
        assert_eq!((got.copied, got.envelope.size), (4, 10));
        assert_eq!(&buffer, b"0123\xee\xee", "nothing past the end of what was given");
        assert_eq!(SIZE.load(SeqCst), 4);
        P5.join();
    }

    fn a_sender_for_someone_else_is_passed_over() {
        static BOX: Mailbox<0> = Mailbox::new();
        static GO: Semaphore = Semaphore::new(0, 1);
        reset();
        P6.run(|| {
            GO.take(Timeout::Forever).unwrap();
            let mut buffer = [0; 8];
            let got = BOX.recv(None, &mut buffer, 0, Timeout::Forever).unwrap();
            assert_eq!(&buffer[..got.copied], b"for p6");
            INFO.store(1, SeqCst);
        });
        P5.run(|| {
            let sent = BOX.send(1, b"for p6", P6.thread.id(), Timeout::Forever).unwrap();
            SIZE.store(sent.size as u32, SeqCst);
        });
        let mut buffer = [0; 8];
        assert!(matches!(BOX.recv(None, &mut buffer, 0, Timeout::NoWait), Err(WaitError::WouldBlock)));
        assert_eq!(SIZE.load(SeqCst), 0);
        GO.give();
        assert_eq!((INFO.load(SeqCst), SIZE.load(SeqCst)), (1, 6));
        P5.join();
        P6.join();
    }

    fn a_message_for_one_receiver_goes_past_a_more_urgent_one() {
        static BOX: Mailbox<0> = Mailbox::new();
        reset();
        P6.run(|| {
            BOX.recv(None, &mut [], 0, Timeout::Forever).unwrap();
            order(6);
        });
        P5.run(|| {
            BOX.recv(None, &mut [], 0, Timeout::Forever).unwrap();
            order(5);
        });
        BOX.send(0, b"", P6.thread.id(), Timeout::NoWait).unwrap();
        assert_eq!(take_order(), 6);
        BOX.send(0, b"", None, Timeout::NoWait).unwrap();
        assert_eq!(take_order(), 5);
        P5.join();
        P6.join();
    }

    fn a_receiver_only_hears_from_who_it_asked_for() {
        static BOX: Mailbox<0> = Mailbox::new();
        reset();
        MAIN_ID.set(current());
        P6.run(|| {
            let mut buffer = [0; 8];
            let got = BOX.recv(MAIN_ID.get(), &mut buffer, 0, Timeout::Forever).unwrap();
            assert_eq!(&buffer[..got.copied], b"main");
            STAGE.store(1, SeqCst);
        });
        P5.run(|| {
            assert!(matches!(BOX.send(0, b"p5", None, Timeout::NoWait), Err(WaitError::WouldBlock)));
            assert!(matches!(
                BOX.send(0, b"p5", None, Timeout::from_millis(2)),
                Err(WaitError::TimedOut)
            ));
        });
        P5.join();
        assert_eq!(STAGE.load(SeqCst), 0);
        BOX.send(0, b"main", None, Timeout::NoWait).unwrap();
        assert_eq!(STAGE.load(SeqCst), 1);
        P6.join();
    }

    fn a_wait_that_runs_out_leaves_nothing_behind() {
        static BOX: Mailbox<0> = Mailbox::new();
        let mut buffer = [0; 4];
        assert!(matches!(BOX.recv(None, &mut buffer, 0, Timeout::from_millis(2)), Err(WaitError::TimedOut)));
        assert!(matches!(BOX.send(0, b"x", None, Timeout::from_millis(2)), Err(WaitError::TimedOut)));
        assert!(matches!(BOX.send(0, b"x", None, Timeout::NoWait), Err(WaitError::WouldBlock)));
        assert!(matches!(BOX.recv(None, &mut buffer, 0, Timeout::NoWait), Err(WaitError::WouldBlock)));
    }

    fn the_most_urgent_sender_goes_first() {
        static BOX: Mailbox<0> = Mailbox::new();
        reset();
        P6.run(|| {
            BOX.send(6, b"", None, Timeout::Forever).unwrap();
        });
        P5.run(|| {
            BOX.send(5, b"", None, Timeout::Forever).unwrap();
        });
        let first = BOX.recv(None, &mut [], 0, Timeout::NoWait).unwrap();
        let second = BOX.recv(None, &mut [], 0, Timeout::NoWait).unwrap();
        assert_eq!((first.envelope.info, second.envelope.info), (5, 6));
        P5.join();
        P6.join();
    }

    fn an_async_message_waits_in_the_mailbox_and_its_semaphore_says_when_it_went() {
        static BOX: Mailbox<2> = Mailbox::new();
        static DONE: Semaphore = Semaphore::new(0, 2);
        BOX.send_async(1, b"first", None, Some(&DONE)).unwrap();
        BOX.send_async(2, b"second", None, None).unwrap();
        assert_eq!(BOX.send_async(3, b"third", None, None), Err(MailboxFull));
        assert_eq!(BOX.async_waiting(), 2);
        assert_eq!(DONE.count(), 0);
        let mut buffer = [0; 8];
        let got = BOX.recv(None, &mut buffer, 0, Timeout::NoWait).unwrap();
        assert_eq!(&buffer[..got.copied], b"first", "equals go in the order they came");
        assert_eq!(got.envelope.sender, current());
        assert_eq!(DONE.count(), 1);
        let got = BOX.recv(None, &mut buffer, 0, Timeout::NoWait).unwrap();
        assert_eq!(&buffer[..got.copied], b"second");
        assert_eq!(BOX.async_waiting(), 0);
        BOX.send_async(3, b"third", None, None).unwrap();
        assert_eq!(BOX.recv(None, &mut buffer, 0, Timeout::NoWait).unwrap().envelope.info, 3);
    }

    fn an_async_message_goes_straight_to_a_receiver_already_there() {
        static BOX: Mailbox<1> = Mailbox::new();
        static DONE: Semaphore = Semaphore::new(0, 1);
        reset();
        P5.run(|| {
            let mut buffer = [0; 8];
            let got = BOX.recv(None, &mut buffer, 0, Timeout::Forever).unwrap();
            assert_eq!(&buffer[..got.copied], b"now");
            STAGE.store(1, SeqCst);
        });
        BOX.send_async(0, b"now", None, Some(&DONE)).unwrap();
        assert_eq!(STAGE.load(SeqCst), 1);
        assert_eq!(BOX.async_waiting(), 0);
        assert_eq!(DONE.count(), 1);
        P5.join();
    }

    fn a_more_urgent_async_message_goes_ahead_of_a_blocked_sender() {
        static BOX: Mailbox<1> = Mailbox::new();
        reset();
        // Async from P5, and a blocked sender at P6, which arrives afterwards and is less urgent.
        P5.run(|| BOX.send_async(5, b"", None, None).unwrap());
        P5.join();
        P6.run(|| {
            BOX.send(6, b"", None, Timeout::Forever).unwrap();
        });
        assert_eq!(BOX.recv(None, &mut [], 0, Timeout::NoWait).unwrap().envelope.info, 5);
        assert_eq!(BOX.recv(None, &mut [], 0, Timeout::NoWait).unwrap().envelope.info, 6);
        P6.join();
    }

    fn a_deferred_read_keeps_the_sender_waiting_past_its_timeout() {
        static BOX: Mailbox<0> = Mailbox::new();
        // Its timeout is for finding someone, and it's over once it has. On a host stalled for longer than
        // that before main gets to it, nobody was found, so that's another go.
        fn sender() {
            match BOX.send(9, b"later", None, Timeout::from_millis(200)) {
                Ok(sent) => {
                    SIZE.store(sent.size as u32, SeqCst);
                    INFO.store(sent.info, SeqCst);
                    STAGE.store(1, SeqCst);
                }
                Err(_) => STAGE.store(2, SeqCst),
            }
        }
        reset();
        P5.run(sender);
        let pending = loop {
            match BOX.recv_deferred(None, 42, Timeout::NoWait) {
                Ok(pending) => break pending,
                Err(_) => {
                    P5.join();
                    reset();
                    P5.run(sender);
                }
            }
        };
        assert_eq!(pending.envelope().size, 5);
        hermes::thread::sleep(400);
        assert_eq!(STAGE.load(SeqCst), 0, "it waits for the read, however long, and doesn't time out");
        let mut buffer = [0; 8];
        assert_eq!(pending.read(&mut buffer), 5);
        assert_eq!(&buffer[..5], b"later");
        assert_eq!(STAGE.load(SeqCst), 1);
        assert_eq!((SIZE.load(SeqCst), INFO.load(SeqCst)), (5, 42));
        P5.join();
    }

    fn a_deferred_receiver_that_arrives_first_holds_up_the_sender_too() {
        static BOX: Mailbox<0> = Mailbox::new();
        reset();
        P6.run(|| {
            let pending = BOX.recv_deferred(None, 7, Timeout::Forever).unwrap();
            assert_eq!(pending.envelope().size, 4);
            STAGE.store(1, SeqCst);
            // Lets the sender, which is less urgent than nobody here, have a go at running.
            hermes::thread::sleep(5);
            assert_eq!(SIZE.load(SeqCst), 0, "not let go until read");
            let mut buffer = [0; 2];
            assert_eq!(pending.read(&mut buffer), 2);
            assert_eq!(&buffer, b"wa");
        });
        let sent = BOX.send(3, b"wait", None, Timeout::Forever).unwrap();
        SIZE.store(sent.size as u32, SeqCst);
        assert_eq!(STAGE.load(SeqCst), 1);
        assert_eq!((sent.size, sent.info), (2, 7));
        P6.join();
    }

    fn dropping_a_deferred_message_tells_the_sender_none_went() {
        static BOX: Mailbox<1> = Mailbox::new();
        static DONE: Semaphore = Semaphore::new(0, 1);
        reset();
        P5.run(|| {
            let sent = BOX.send(0, b"unwanted", None, Timeout::Forever).unwrap();
            SIZE.store(sent.size as u32 + 100, SeqCst);
        });
        drop(BOX.recv_deferred(None, 0, Timeout::NoWait).unwrap());
        assert_eq!(SIZE.load(SeqCst), 100);
        P5.join();
        BOX.send_async(0, b"also", None, Some(&DONE)).unwrap();
        let pending = BOX.recv_deferred(None, 0, Timeout::NoWait).unwrap();
        assert_eq!(DONE.count(), 0, "not until it's been dealt with");
        drop(pending);
        assert_eq!(DONE.count(), 1);
    }

    fn big_messages_go_back_and_forth_intact() {
        const SIZE_OF: usize = 512;
        static BOX: Mailbox<0> = Mailbox::new();
        static BACK: Mailbox<0> = Mailbox::new();
        P5.run(|| {
            for round in 0..200u32 {
                let mut buffer = [0u8; SIZE_OF];
                let got = BOX.recv(None, &mut buffer, 0, Timeout::Forever).unwrap();
                assert_eq!(got.copied, SIZE_OF);
                assert!(buffer.iter().all(|b| *b == round as u8));
                for b in &mut buffer {
                    *b = !*b;
                }
                BACK.send(round, &buffer, None, Timeout::Forever).unwrap();
            }
        });
        for round in 0..200u32 {
            BOX.send(round, &[round as u8; SIZE_OF], None, Timeout::Forever).unwrap();
            let mut buffer = [0u8; SIZE_OF];
            let got = BACK.recv(None, &mut buffer, 0, Timeout::Forever).unwrap();
            assert_eq!(got.envelope.info, round);
            assert!(buffer.iter().all(|b| *b == !(round as u8)));
        }
        P5.join();
    }
}

/// Who a test wants to hear from, set before the thread that needs it starts.
struct IdCell(AtomicU32);

impl IdCell {
    fn set(&self, id: hermes::ThreadId) {
        self.0.store(u32::from(id.0) + 1, SeqCst);
    }

    fn get(&self) -> Option<hermes::ThreadId> {
        match self.0.load(SeqCst) {
            0 => None,
            id => Some(hermes::ThreadId(id as u16 - 1)),
        }
    }
}

static MAIN_ID: IdCell = IdCell(AtomicU32::new(0));

hermes::ktest_main!("mailbox");
