//! CAN on the loopback controller, which hands every frame sent straight back, so no bus is needed:
//!
//! First raw frames: three receive filters, one for an exact identifier, one for a range by its
//! mask, and one for every extended identifier, and frames sent past them to show which gets what.
//! Then ISO-TP, for messages longer than a frame, between a tester on the main thread and an ECU on
//! a thread of its own: a diagnostic request, an answer of several frames, and a long block sent
//! in blocks of eight frames at a time, the pace the ECU asks for.
//!
//!     bazel run //samples/can_isotp:can_isotp_qemu_riscv64
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
// Cortex-M0 and RV32E can't add atomically by themselves, and this does it for them.
use hermes::can::{self, Filter, Frame, Id, Mode};
use hermes::isotp::Channel;
use hermes::sync::{MsgQueue, Semaphore};
use hermes::time::Timeout;
use hermes::{ExitCode, println};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::can::CanRef;

const WAIT: Timeout = Timeout::from_millis(30_000);

fn controller() -> CanRef {
    can::get("loopback0").expect("the overlay has it")
}

/// What a filter has let through, with the filter's own number.
static RECEIVED: MsgQueue<(Frame, usize), 8> = MsgQueue::new();

/// A filter's callback, which may be in an interrupt: it only passes the frame on.
fn on_frame(frame: &Frame, filter: usize) {
    RECEIVED.put((*frame, filter), Timeout::NoWait).unwrap();
}

const FILTER_NAMES: [&str; 3] = ["exact 0x123", "0x200 to 0x20f", "any extended"];

/// Bytes in hex, with a space between.
struct Hex<'a>(&'a [u8]);

impl core::fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (at, byte) in self.0.iter().enumerate() {
            write!(f, "{}{:02x}", if at == 0 { "" } else { " " }, byte)?;
        }
        Ok(())
    }
}

/// A frame as candump shows it.
struct Shown<'a>(&'a Frame);

impl core::fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.0.id() {
            Id::Standard(id) => write!(f, "{:03x}", id)?,
            Id::Extended(id) => write!(f, "{:08x}", id)?,
        }
        write!(f, " [{}]", self.0.len())?;
        if !self.0.is_empty() {
            write!(f, " {}", Hex(self.0.bytes()))?;
        }
        Ok(())
    }
}

fn raw_frames() {
    let can = controller();
    let filters = [
        can.add_rx_filter(Filter::exact(Id::Standard(0x123)), on_frame, 0)
            .unwrap(),
        can.add_rx_filter(Filter::new(Id::Standard(0x200), 0x7f0), on_frame, 1)
            .unwrap(),
        can.add_rx_filter(Filter::all_extended(), on_frame, 2).unwrap(),
    ];
    let frames = [
        Frame::data(Id::Standard(0x123), &[0x01, 0x02, 0x03]).unwrap(),
        Frame::data(Id::Standard(0x124), &[0xff]).unwrap(),
        Frame::data(Id::Standard(0x20a), &[0xca, 0xfe]).unwrap(),
        Frame::data(Id::Extended(0x18da_f110), &[0x02, 0x10, 0x03]).unwrap(),
        Frame::data(Id::Standard(0x300), &[]).unwrap(),
    ];
    for frame in &frames {
        can.send(frame).unwrap();
        println!("sent {}", Shown(frame));
        while let Ok((frame, filter)) = RECEIVED.get(Timeout::NoWait) {
            println!("  got {} through filter {}", Shown(&frame), FILTER_NAMES[filter]);
        }
    }
    for filter in filters {
        can.remove_rx_filter(filter).unwrap();
    }
}

// The identifiers OBD-II uses for the first ECU.
const TESTER_ID: Id = Id::Standard(0x7e0);
const ECU_ID: Id = Id::Standard(0x7e8);

static TESTER: Channel = Channel::new();
static ECU: Channel = Channel::new();
static ECU_LISTENING: Semaphore = Semaphore::new(0, 1);

/// Read the identifier F190, which is the vehicle's VIN.
const REQUEST: [u8; 3] = [0x22, 0xf1, 0x90];
const VIN: &[u8; 17] = b"1HGCM82633A004352";
const BLOCK: usize = 1000;
const BLOCK_SIZE: u8 = 8;
const SEPARATION_MS: u8 = 1;

/// Frames on the controller with each identifier, counted by another filter as they go by.
static TESTER_FRAMES: AtomicU32 = AtomicU32::new(0);
static ECU_FRAMES: AtomicU32 = AtomicU32::new(0);

fn count_frame(frame: &Frame, _: usize) {
    if frame.id() == TESTER_ID {
        TESTER_FRAMES.fetch_add(1, SeqCst);
    } else if frame.id() == ECU_ID {
        ECU_FRAMES.fetch_add(1, SeqCst);
    }
}

const fn block_byte(at: usize) -> u8 {
    (at * 7 + at / 256) as u8
}

/// The long block, made when the image is built, so that it's in flash rather than on a stack.
static BLOCK_DATA: [u8; BLOCK] = {
    let mut block = [0; BLOCK];
    let mut at = 0;
    while at < BLOCK {
        block[at] = block_byte(at);
        at += 1;
    }
    block
};

/// The ECU: answers the request with the VIN, then takes a long block at the pace it asks for.
fn ecu() {
    let open = ECU.open(controller(), ECU_ID, TESTER_ID).unwrap();
    ECU_LISTENING.give();
    let mut message = [0; BLOCK];
    let length = open.receive(&mut message, 0, 0, WAIT).unwrap();
    println!("ecu: got request {}", Hex(&message[..length]));
    let mut answer = [0; 3 + VIN.len()];
    answer[0] = message[0] + 0x40;
    answer[1..3].copy_from_slice(&message[1..3]);
    answer[3..].copy_from_slice(VIN);
    open.send(&answer).unwrap();
    let length = open.receive(&mut message, BLOCK_SIZE, SEPARATION_MS, WAIT).unwrap();
    let whole = message[..length] == BLOCK_DATA;
    println!(
        "ecu: got a block of {} bytes, {}",
        length,
        if whole { "all as sent" } else { "not as sent" }
    );
}

hermes::thread!(ECU_THREAD, stack = 4096, priority = 12, ecu);

fn isotp() {
    let counter = controller()
        .add_rx_filter(Filter::all_standard(), count_frame, 0)
        .unwrap();
    // Frames for a channel wait in its queue until it reads them, but only once it's open.
    let tester = TESTER.open(controller(), TESTER_ID, ECU_ID).unwrap();
    ECU_THREAD.start();
    ECU_LISTENING.take(WAIT).unwrap();
    println!("tester: sending request {}", Hex(&REQUEST));
    tester.send(&REQUEST).unwrap();
    let mut answer = [0; 64];
    let length = tester.receive(&mut answer, 0, 0, WAIT).unwrap();
    let vin = core::str::from_utf8(&answer[3..length]).unwrap_or("<not text>");
    println!(
        "tester: got {} bytes back, {} and VIN {}",
        length,
        Hex(&answer[..3]),
        vin
    );
    println!("tester: sending a block of {} bytes", BLOCK);
    tester.send(&BLOCK_DATA).unwrap();
    ECU_THREAD.join();
    controller().remove_rx_filter(counter).unwrap();
    println!(
        "frames: {} from the tester, {} from the ECU",
        TESTER_FRAMES.load(SeqCst),
        ECU_FRAMES.load(SeqCst)
    );
}

fn entry() {
    println!("Hermes CAN and ISO-TP sample");
    let can = controller();
    can.set_mode(Mode::Loopback).unwrap();
    can.set_bitrate(500_000).unwrap();
    can.start().unwrap();
    raw_frames();
    isotp();
    can.stop().unwrap();
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
