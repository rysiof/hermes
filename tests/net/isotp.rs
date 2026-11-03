//! ISO-TP across Zephyr's loopback CAN controller, on every board, with an end on each of two threads, as it would
//! be on a real bus. What's being shown is the blocking and the timing: the rules are tested on the host.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::can::{self, Id, Mode};
use hermes::isotp::{Channel, Error, IsoTpError};
use hermes::sync::Semaphore;
use hermes::time::{Timeout, millis_to_ticks, now};

const THREAD_STACK: usize = 16384;

fn seconds(count: u64) -> Timeout {
    Timeout::Ticks(millis_to_ticks(count * 1000))
}

fn controller() -> hermes_drivers::can::CanRef {
    can::get("loopback0").expect("it should have started")
}

fn start_controller() {
    static STARTED: AtomicU32 = AtomicU32::new(0);
    if STARTED.swap(1, SeqCst) == 0 {
        controller().set_mode(Mode::Loopback).unwrap();
        controller().start().unwrap();
    }
}

static CHANNEL_A: Channel = Channel::new();
static CHANNEL_B: Channel = Channel::new();
const ID_A: Id = Id::Standard(0x100);
const ID_B: Id = Id::Standard(0x101);

fn pattern(at: usize) -> u8 {
    ((at * 13) ^ (at >> 4)) as u8
}

static READY: Semaphore = Semaphore::new(0, 1);
static LENGTH: AtomicUsize = AtomicUsize::new(0);
static BLOCK_SIZE: AtomicU32 = AtomicU32::new(0);
static SEPARATION: AtomicU32 = AtomicU32::new(0);
static BAD_AT: AtomicUsize = AtomicUsize::new(usize::MAX);

fn receiver() {
    let open = CHANNEL_B.open(controller(), ID_B, ID_A).unwrap();
    READY.give();
    let mut message = [0; 4095];
    let length = open
        .receive(
            &mut message,
            BLOCK_SIZE.load(SeqCst) as u8,
            SEPARATION.load(SeqCst) as u8,
            seconds(30),
        )
        .unwrap();
    LENGTH.store(length, SeqCst);
    let wrong = message[..length]
        .iter()
        .enumerate()
        .position(|(at, byte)| *byte != pattern(at));
    BAD_AT.store(wrong.unwrap_or(usize::MAX), SeqCst);
}

hermes::thread!(RECEIVER, stack = THREAD_STACK, priority = 12, receiver);

fn send_and_check(length: usize, block_size: u8, separation: u8) {
    start_controller();
    BLOCK_SIZE.store(u32::from(block_size), SeqCst);
    SEPARATION.store(u32::from(separation), SeqCst);
    LENGTH.store(0, SeqCst);
    RECEIVER.start();
    READY.take(seconds(10)).unwrap();
    let open = CHANNEL_A.open(controller(), ID_A, ID_B).unwrap();
    let mut message = [0; 4095];
    for (at, byte) in message[..length].iter_mut().enumerate() {
        *byte = pattern(at);
    }
    open.send(&message[..length]).unwrap();
    RECEIVER.join();
    assert_eq!(LENGTH.load(SeqCst), length);
    assert_eq!(BAD_AT.load(SeqCst), usize::MAX, "a byte came through wrong");
}

hermes::ktest! {
    fn a_message_that_fits_in_a_frame() {
        send_and_check(5, 0, 0);
    }

    fn a_message_of_many_frames_all_at_once() {
        send_and_check(2000, 0, 0);
    }

    fn the_longest_message_in_blocks() {
        send_and_check(4095, 8, 0);
    }

    fn the_receiver_asks_for_time_and_gets_it() {
        // 9 consecutive frames, at 2 ms apart at least.
        let start = now();
        send_and_check(70, 0, 2);
        assert!(now() - start >= millis_to_ticks(16), "{}", now() - start);
    }

    fn nobody_to_answer_is_a_timeout_and_too_long_is_refused() {
        start_controller();
        let open = CHANNEL_A.open(controller(), ID_A, ID_B).unwrap();
        assert_eq!(open.send(&[0; 20]), Err(Error::TimedOut));
        assert_eq!(open.send(&[]), Err(Error::IsoTp(IsoTpError::BadLength)));
        assert_eq!(open.send(&[0; 4096]), Err(Error::IsoTp(IsoTpError::BadLength)));
    }
}

hermes::ktest_main!("isotp");
