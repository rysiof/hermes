//! ISO-TP as its 2016 edition has it: CAN FD frames, and messages past 4095 bytes. On every board through the
//! loopback controller, and on `qemu_versal` from one CANFD controller to the other, through QEMU's bus. An end
//! on each of two threads, as on a real bus. The rules are tested on the host.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::can::{self, Filter, Frame, Id, Mode};
use hermes::isotp::{Channel, Error, IsoTpError, Options};
use hermes::sync::Semaphore;
use hermes::time::{Timeout, millis_to_ticks};
use hermes_drivers::can::CanRef;

#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const THREAD_STACK: usize = 16384;
const LONGEST: usize = 10_000;

fn seconds(count: u64) -> Timeout {
    Timeout::Ticks(millis_to_ticks(count * 1000))
}

/// The sender's controller and the receiver's: two on a bus where there are, and otherwise the loopback
/// one, which hears itself.
fn controllers() -> (CanRef, CanRef) {
    match (can::get("can0"), can::get("can1")) {
        (Some(a), Some(b)) => (a, b),
        _ => {
            let loopback = can::get("loopback0").expect("the overlay has one or the other");
            (loopback, loopback)
        }
    }
}

fn start_controllers() {
    static STARTED: AtomicU32 = AtomicU32::new(0);
    if STARTED.swap(1, SeqCst) != 0 {
        return;
    }
    let (a, b) = controllers();
    let looped = core::ptr::eq(a as *const _ as *const u8, b as *const _ as *const u8);
    let both = [a, b];
    for can in &both[..if looped { 1 } else { 2 }] {
        can.set_mode(if looped { Mode::Loopback } else { Mode::Normal })
            .unwrap();
        can.set_fd_mode(true).unwrap();
        can.set_bitrate(500_000).unwrap();
        can.set_bitrate_data(2_000_000).unwrap();
        can.start().unwrap();
    }
}

static CHANNEL_A: Channel = Channel::new();
static CHANNEL_B: Channel = Channel::new();
const ID_A: Id = Id::Standard(0x100);
const ID_B: Id = Id::Standard(0x101);

fn pattern(at: usize) -> u8 {
    ((at * 13) ^ (at >> 4) ^ (at >> 12)) as u8
}

struct Buffer(core::cell::UnsafeCell<[u8; LONGEST]>);

// SAFETY: the sender's is only touched by the test's thread, and the receiver's by the receiver's,
// with `join` between them and whoever checks it.
unsafe impl Sync for Buffer {}

static SENT: Buffer = Buffer(core::cell::UnsafeCell::new([0; LONGEST]));
static GOT: Buffer = Buffer(core::cell::UnsafeCell::new([0; LONGEST]));

static READY: Semaphore = Semaphore::new(0, 1);
static LENGTH: AtomicUsize = AtomicUsize::new(0);
static BLOCK_SIZE: AtomicU32 = AtomicU32::new(0);
static FRAME_LEN: AtomicUsize = AtomicUsize::new(64);
static BAD_AT: AtomicUsize = AtomicUsize::new(usize::MAX);

fn options() -> Options {
    let frame_len = FRAME_LEN.load(SeqCst);
    Options {
        frame_len,
        brs: frame_len > 8,
    }
}

fn receiver() {
    let open = CHANNEL_B.open_with(controllers().1, ID_B, ID_A, options()).unwrap();
    READY.give();
    // SAFETY: as `Buffer` says.
    let message = unsafe { &mut *GOT.0.get() };
    let length = open
        .receive(message, BLOCK_SIZE.load(SeqCst) as u8, 0, seconds(30))
        .unwrap();
    LENGTH.store(length, SeqCst);
    let wrong = message[..length]
        .iter()
        .enumerate()
        .position(|(at, byte)| *byte != pattern(at));
    BAD_AT.store(wrong.unwrap_or(usize::MAX), SeqCst);
}

hermes::thread!(RECEIVER, stack = THREAD_STACK, priority = 12, receiver);

/// Frames on the receiver's controller from the sender, and how many of them were CAN FD's, switching rate.
static FRAMES: AtomicU32 = AtomicU32::new(0);
static FD_FRAMES: AtomicU32 = AtomicU32::new(0);
static LONGEST_FRAME: AtomicU32 = AtomicU32::new(0);

fn count(frame: &Frame, _arg: usize) {
    FRAMES.store(FRAMES.load(SeqCst) + 1, SeqCst);
    if frame.is_fd() && frame.brs() {
        FD_FRAMES.store(FD_FRAMES.load(SeqCst) + 1, SeqCst);
    }
    if frame.len() as u32 > LONGEST_FRAME.load(SeqCst) {
        LONGEST_FRAME.store(frame.len() as u32, SeqCst);
    }
}

/// Sends a message of this length, and says how many frames it took.
fn send_and_check(length: usize, frame_len: usize, block_size: u8) -> u32 {
    start_controllers();
    FRAME_LEN.store(frame_len, SeqCst);
    BLOCK_SIZE.store(u32::from(block_size), SeqCst);
    LENGTH.store(0, SeqCst);
    FRAMES.store(0, SeqCst);
    FD_FRAMES.store(0, SeqCst);
    LONGEST_FRAME.store(0, SeqCst);
    let counter = controllers().1.add_rx_filter(Filter::exact(ID_A), count, 0).unwrap();
    RECEIVER.start();
    READY.take(seconds(10)).unwrap();
    let open = CHANNEL_A.open_with(controllers().0, ID_A, ID_B, options()).unwrap();
    // SAFETY: as `Buffer` says.
    let message = unsafe { &mut *SENT.0.get() };
    for (at, byte) in message[..length].iter_mut().enumerate() {
        *byte = pattern(at);
    }
    open.send(&message[..length]).unwrap();
    RECEIVER.join();
    controllers().1.remove_rx_filter(counter).unwrap();
    assert_eq!(LENGTH.load(SeqCst), length);
    assert_eq!(BAD_AT.load(SeqCst), usize::MAX, "a byte came through wrong");
    FRAMES.load(SeqCst)
}

hermes::ktest! {
    fn a_single_frame_holds_62_bytes() {
        assert_eq!(send_and_check(62, 64, 0), 1);
        assert_eq!(FD_FRAMES.load(SeqCst), 1);
        assert_eq!(send_and_check(40, 64, 0), 1);
        // Padded to the next length a code says.
        assert_eq!(LONGEST_FRAME.load(SeqCst), 48);
    }

    fn a_long_message_goes_in_frames_of_64() {
        // A first frame of 62 bytes, then 63 a frame.
        let frames = send_and_check(2000, 64, 8);
        assert_eq!(frames, 1 + (2000 - 62usize).div_ceil(63) as u32);
        assert_eq!(FD_FRAMES.load(SeqCst), frames);
        assert_eq!(LONGEST_FRAME.load(SeqCst), 64);
    }

    fn past_4095_bytes_by_the_escape() {
        let frames = send_and_check(LONGEST, 64, 0);
        // The escaped first frame carries 58.
        assert_eq!(frames, 1 + (LONGEST - 58).div_ceil(63) as u32);
    }

    fn past_4095_bytes_on_classic_frames_too() {
        let frames = send_and_check(5000, 8, 16);
        assert_eq!(frames, 1 + (5000 - 2usize).div_ceil(7) as u32);
        assert_eq!(FD_FRAMES.load(SeqCst), 0);
    }

    fn frames_of_a_length_in_between() {
        send_and_check(500, 20, 4);
        assert_eq!(LONGEST_FRAME.load(SeqCst), 20);
    }

    fn a_length_no_frame_has_is_refused() {
        start_controllers();
        let options = Options {
            frame_len: 13,
            brs: false,
        };
        let open = CHANNEL_A.open_with(controllers().0, ID_A, ID_B, options).unwrap();
        assert_eq!(open.send(&[0; 20]), Err(Error::IsoTp(IsoTpError::BadLength)));
        let options = Options {
            frame_len: 65,
            brs: false,
        };
        assert!(matches!(
            CHANNEL_A.open_with(controllers().0, ID_A, ID_B, options),
            Err(Error::IsoTp(IsoTpError::BadLength))
        ));
    }
}

hermes::ktest_main!("isotp_fd");
