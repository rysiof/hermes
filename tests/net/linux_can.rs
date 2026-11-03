//! Linux's own CAN stack on the other end, through QEMU's `can-host-socketcan` and a vcan interface: its ISO-TP
//! sockets, a UDS tester over them, and its J1939 sockets, by `tests/net/linux_peer.py`. On Versal's CANFD with
//! CAN FD frames, and on a Kvaser PCIcan with classic ones. This side runs the image's own ISO-TP, UDS server
//! and J1939 node; the far end says whether what it got was right, and the run fails if it says not.
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::can::{self, Frame, Id, Mode};
use hermes::isotp::{Channel, Options};
use hermes::j1939::{GLOBAL, Inbox, Message, Name, Node, Pgn};
use hermes::time::{Timeout, uptime_millis};
use hermes::uds::{Application, Context, Nrc, Progress, Served, Server, Timing, XorAlgorithm, serve};
use hermes_drivers::can::CanRef;

#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const SECRET: [u8; 4] = [0xde, 0xad, 0xbe, 0xef];

fn controller() -> CanRef {
    can::get("can0").expect("the overlay has it")
}

fn fd() -> bool {
    controller().capabilities().fd
}

struct Big(UnsafeCell<[u8; 9000]>);

// SAFETY: only the test's one thread touches it.
unsafe impl Sync for Big {}

static MESSAGE: Big = Big(UnsafeCell::new([0; 9000]));
static REVERSED: Big = Big(UnsafeCell::new([0; 9000]));
static CHANNEL: Channel = Channel::new();

/// Linux's: what the 2016 edition is to it, and to this.
fn options() -> Options {
    if fd() { Options::FD } else { Options::CLASSIC }
}

struct Ecu {
    name: [u8; 16],
    name_length: usize,
    checking: u32,
}

impl Application for Ecu {
    fn read_data(&mut self, _context: Context, identifier: u16, out: &mut [u8]) -> Result<usize, Nrc> {
        let data: &[u8] = match identifier {
            0xf190 => b"WVWZZZ1JZXW000001",
            0xf18c => &self.name[..self.name_length],
            _ => return Err(Nrc::RequestOutOfRange),
        };
        out.get_mut(..data.len())
            .ok_or(Nrc::ResponseTooLong)?
            .copy_from_slice(data);
        Ok(data.len())
    }

    fn write_data(&mut self, context: Context, identifier: u16, data: &[u8]) -> Result<(), Nrc> {
        if identifier != 0xf18c || data.len() > self.name.len() {
            return Err(Nrc::RequestOutOfRange);
        }
        if context.unlocked.is_none() {
            return Err(Nrc::SecurityAccessDenied);
        }
        self.name[..data.len()].copy_from_slice(data);
        self.name_length = data.len();
        Ok(())
    }

    fn routine(
        &mut self,
        _context: Context,
        control: u8,
        identifier: u16,
        _data: &[u8],
        out: &mut [u8],
    ) -> Result<Progress<usize>, Nrc> {
        if identifier != 0x0202 || control != 1 {
            return Err(Nrc::RequestOutOfRange);
        }
        self.checking += 1;
        if self.checking < 3 {
            return Ok(Progress::Pending);
        }
        out[0] = 0;
        Ok(Progress::Done(1))
    }
}

static INBOX: Inbox = Inbox::new();
static FROM_LINUX: AtomicU32 = AtomicU32::new(0);
static FINISHED: AtomicU32 = AtomicU32::new(0);

fn on_message(message: &Message) {
    if message.pgn != Pgn(0xef00) || message.source != 0x20 {
        return;
    }
    if message.data == [0, 1] {
        FINISHED.store(1, SeqCst);
        return;
    }
    let right = message.data.len() == 1000
        && message
            .data
            .iter()
            .enumerate()
            .all(|(at, byte)| *byte == (at * 3 + 1) as u8);
    // SAFETY: this thread's alone.
    let keep = unsafe { &mut *MESSAGE.0.get() };
    keep[..message.data.len()].copy_from_slice(message.data);
    FROM_LINUX.store(if right { message.data.len() as u32 } else { u32::MAX }, SeqCst);
}

hermes::ktest! {
    fn linux_is_the_other_end() {
        let can = controller();
        can.set_mode(Mode::Normal).unwrap();
        can.set_bitrate(500_000).unwrap();
        if can.capabilities().fd {
            can.set_fd_mode(true).unwrap();
            can.set_bitrate_data(2_000_000).unwrap();
        }
        can.start().unwrap();
        let hello = if fd() {
            Frame::fd(Id::Standard(0x7ff), &[0x48; 12]).unwrap()
        } else {
            Frame::data(Id::Standard(0x7ff), &[0x48]).unwrap()
        };
        can.send(&hello).unwrap();

        // ISO-TP: whatever comes, back reversed, until "end".
        let open = CHANNEL.open_with(can, Id::Standard(0x7e8), Id::Standard(0x7e0), options()).unwrap();
        // SAFETY: this thread's alone.
        let (message, reversed) = unsafe { (&mut *MESSAGE.0.get(), &mut *REVERSED.0.get()) };
        let mut echoed = 0;
        loop {
            // No more at once than the controller's FIFO holds, as when QEMU's held up, what Linux has sent
            // meanwhile comes all together, however far apart it was sent: CANFD's has 64, and an SJA1000's
            // 64 bytes are five classic frames.
            let block_size = if fd() { 16 } else { 4 };
            let length = open.receive(message, block_size, 0, Timeout::from_millis(30_000)).unwrap();
            if &message[..length] == b"end" {
                break;
            }
            for (at, byte) in message[..length].iter().enumerate() {
                reversed[length - 1 - at] = *byte;
            }
            open.send(&reversed[..length]).unwrap();
            echoed += 1;
        }
        assert!(echoed >= 7, "{echoed}");

        // UDS: served until the tester resets it.
        let ecu = Ecu { name: [0; 16], name_length: 0, checking: 0 };
        let mut server: Server<Ecu, XorAlgorithm, 130> = Server::new(ecu, XorAlgorithm::new(SECRET, 9), Timing::DEFAULT);
        let mut request = [0; 130];
        let mut response = [0; 64];
        assert_eq!(serve(&open, &mut server, &mut request, &mut response, &|| false), Served::Reset(1));
        drop(open);

        // J1939: claim 0x30, take 1000 bytes from Linux, and send it a broadcast and 500 bytes back.
        let name = Name::new(true, 0, 0, 0, 0x81, 0, 0, 0x123, 30);
        let mut node: Node = Node::open(&INBOX, can, name, 0x30).unwrap();
        if !fd() {
            // An SJA1000's FIFO is 64 bytes, four extended frames, and Linux sends what's asked for at once,
            // faster through QEMU than any interrupt takes them out.
            node.set_packets_per_cts(4);
        }
        node.start().unwrap();
        let until = uptime_millis() + 30_000;
        while FROM_LINUX.load(SeqCst) == 0 && uptime_millis() < until {
            node.poll(20, &mut on_message).unwrap();
        }
        assert_eq!(node.address(), Some(0x30));
        assert_eq!(FROM_LINUX.load(SeqCst), 1000, "what Linux sent came whole");
        let broadcast: [u8; 100] = core::array::from_fn(|at| at as u8);
        node.send_and_wait(6, Pgn(0xfeca), GLOBAL, &broadcast, 5000, &mut on_message).unwrap();
        for (at, byte) in message[..1000].iter().rev().enumerate() {
            reversed[at] = *byte;
        }
        node.send_and_wait(6, Pgn(0xef00), 0x20, &reversed[..500], 5000, &mut on_message).unwrap();
        let until = uptime_millis() + 30_000;
        while FINISHED.load(SeqCst) == 0 && uptime_millis() < until {
            node.poll(20, &mut on_message).unwrap();
        }
        assert_eq!(FINISHED.load(SeqCst), 1, "Linux said it had it all");
    }
}

hermes::ktest_main!("linux_can");
