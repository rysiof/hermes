//! An engine ECU and a service tool on one CAN bus: the ECU broadcasts J1939's engine speed and its active
//! faults, and answers UDS diagnostics over ISO-TP, with its firmware updated into a flash partition. The tool
//! claims a J1939 address of its own, listens, and then diagnoses and reprograms the ECU.
//!
//! On every board the bus is the loopback controller, which hears itself. Where a machine has two controllers
//! on one of QEMU's buses, the ECU is on one and the tool on the other: Versal's CANFD, with ISO-TP in CAN FD
//! frames, the ZynqMP's Xilinx CAN, and two Kvaser PCIcans on `q35` and `virt`.
//!
//!     bazel run //samples/can_ecu:can_ecu_qemu_versal_canfd
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::can::{self, Id, Mode};
use hermes::isotp::{Channel, Open, Options};
use hermes::j1939::{GLOBAL, Inbox, Message, Name, Node, Pgn};
use hermes::sync::Semaphore;
use hermes::time::{Timeout, uptime_millis};
use hermes::uds::{
    Application, Client, Context, Error, FlashDownload, Nrc, Progress, Served, Server, Session, Timing, XorAlgorithm,
    serve,
};
use hermes::{ExitCode, print, println};
use hermes_drivers::can::CanRef;

/// The ECU's controller and the tool's, which are the same where there's only the loopback one.
fn controllers() -> (CanRef, CanRef) {
    match (can::get("can0"), can::get("can1")) {
        (Some(ecu), Some(tool)) => (ecu, tool),
        _ => {
            let loopback = can::get("loopback0").expect("the overlay has one or the other");
            (loopback, loopback)
        }
    }
}

fn two_controllers() -> bool {
    can::get("can1").is_some()
}

/// CAN FD where both controllers can, at 2 Mbit/s for the data.
fn fd() -> bool {
    two_controllers() && controllers().0.capabilities().fd
}

fn start_bus() {
    let (ecu, tool) = controllers();
    let both = [ecu, tool];
    let count = if two_controllers() { 2 } else { 1 };
    for can in &both[..count] {
        can.set_mode(if count == 1 { Mode::Loopback } else { Mode::Normal })
            .unwrap();
        can.set_bitrate(500_000).unwrap();
        if fd() {
            can.set_fd_mode(true).unwrap();
            can.set_bitrate_data(2_000_000).unwrap();
        }
        can.start().unwrap();
    }
    println!(
        "bus: {}, {}",
        if count == 1 {
            "one loopback controller"
        } else {
            "two controllers"
        },
        if fd() { "CAN FD" } else { "classic CAN" }
    );
}

// The ECU's diagnostics.

const TESTER_ID: Id = Id::Standard(0x7e0);
const ECU_ID: Id = Id::Standard(0x7e8);
const SECRET: [u8; 4] = [0x4b, 0x45, 0x59, 0x21];
const VIN: &[u8] = b"WVWZZZ1JZXW000001";
const FLASH_BASE: u32 = 0x0800_0000;
const IMAGE: usize = 2048;
/// The longest request: a block of 256 bytes and its service and counter.
const REQUEST: usize = 258;

struct Diagnostics {
    version: [u8; 8],
    version_length: usize,
    flash: FlashDownload,
    checking: u32,
}

impl Diagnostics {
    const fn new() -> Self {
        Self {
            version: *b"1.0.0\0\0\0",
            version_length: 5,
            flash: FlashDownload::new("firmware", FLASH_BASE),
            checking: 0,
        }
    }
}

impl Application for Diagnostics {
    fn read_data(&mut self, _context: Context, identifier: u16, out: &mut [u8]) -> Result<usize, Nrc> {
        let data: &[u8] = match identifier {
            0xf190 => VIN,
            0xf195 => &self.version[..self.version_length],
            _ => return Err(Nrc::RequestOutOfRange),
        };
        out.get_mut(..data.len())
            .ok_or(Nrc::ResponseTooLong)?
            .copy_from_slice(data);
        Ok(data.len())
    }

    fn write_data(&mut self, context: Context, identifier: u16, data: &[u8]) -> Result<(), Nrc> {
        if identifier != 0xf195 {
            return Err(Nrc::RequestOutOfRange);
        }
        if context.unlocked.is_none() {
            return Err(Nrc::SecurityAccessDenied);
        }
        if data.len() > self.version.len() {
            return Err(Nrc::IncorrectMessageLength);
        }
        self.version[..data.len()].copy_from_slice(data);
        self.version_length = data.len();
        Ok(())
    }

    /// 0x0202 checks what's been downloaded, taking a moment over it.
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
        self.checking = 0;
        let (start, size) = self.flash.image();
        let mut crc = 0;
        let mut chunk = [0; 64];
        for at in (0..size).step_by(chunk.len()) {
            let length = chunk.len().min(size - at);
            self.flash.read(start + at, &mut chunk[..length])?;
            crc = hermes::crc::crc32_ieee_update(crc, &chunk[..length]);
        }
        out[..4].copy_from_slice(&crc.to_be_bytes());
        Ok(Progress::Done(4))
    }

    fn download_start(&mut self, context: Context, address: u32, size: u32) -> Result<Progress<()>, Nrc> {
        if context.unlocked.is_none() {
            return Err(Nrc::SecurityAccessDenied);
        }
        self.flash.start(address, size)
    }

    fn download_write(&mut self, offset: u32, data: &[u8]) -> Result<Progress<()>, Nrc> {
        self.flash.write(offset, data)
    }

    fn download_finish(&mut self) -> Result<Progress<()>, Nrc> {
        self.flash.finish()
    }
}

static ECU_CHANNEL: Channel = Channel::new();
static TOOL_CHANNEL: Channel = Channel::new();
static STOP: AtomicBool = AtomicBool::new(false);
static DIAGNOSTICS_READY: Semaphore = Semaphore::new(0, 1);
static TOOL_LISTENING: Semaphore = Semaphore::new(0, 1);
static ENGINE_DONE: Semaphore = Semaphore::new(0, 1);

fn open(channel: &'static Channel, can: CanRef, send: Id, receive: Id) -> Open {
    if fd() {
        channel.open_with(can, send, receive, Options::FD).unwrap()
    } else {
        channel.open(can, send, receive).unwrap()
    }
}

fn diagnostics() {
    let open = open(&ECU_CHANNEL, controllers().0, ECU_ID, TESTER_ID);
    let mut server: Server<Diagnostics, XorAlgorithm, REQUEST> =
        Server::new(Diagnostics::new(), XorAlgorithm::new(SECRET, 0x1234), Timing::DEFAULT);
    let mut request = [0; REQUEST];
    let mut response = [0; 64];
    DIAGNOSTICS_READY.give();
    loop {
        match serve(&open, &mut server, &mut request, &mut response, &|| STOP.load(SeqCst)) {
            Served::Stopped => return,
            // A real ECU resets here. This one starts its diagnostics again, as one would after a reset,
            // keeping what's in flash.
            Served::Reset(_) => {
                let flash = core::mem::replace(&mut server.app().flash, FlashDownload::new("firmware", FLASH_BASE));
                let mut again = Diagnostics::new();
                again.flash = flash;
                server = Server::new(again, XorAlgorithm::new(SECRET, 0x5678), Timing::DEFAULT);
            }
        }
    }
}

hermes::thread!(DIAGNOSTICS, stack = 8192, priority = 10, diagnostics);

// The ECU's J1939: an engine controller.

const EEC1: Pgn = Pgn(61444);
const DM1: Pgn = Pgn(0xfeca);
const ENGINE_ADDRESS: u8 = 0x00;
const TOOL_ADDRESS: u8 = 0xf9;
const BROADCASTS: u32 = 3;

static ENGINE_INBOX: Inbox = Inbox::new();
static TOOL_INBOX: Inbox = Inbox::new();

/// Engine controller 1: engine speed in bytes 4 and 5, at 0.125 rpm a bit.
fn eec1(rpm: u32) -> [u8; 8] {
    let raw = ((rpm * 8) as u16).to_le_bytes();
    [0xff, 0x7d, 0x7d, raw[0], raw[1], 0xff, 0xf0, 0x7d]
}

/// DM1, the active faults: the lamps, then each fault as its SPN, failure mode and count. Two of them make it
/// 10 bytes, which goes by the transport protocol's broadcast.
fn dm1() -> [u8; 10] {
    let fault = |spn: u32, fmi: u8, count: u8| [spn as u8, (spn >> 8) as u8, ((spn >> 16) as u8) << 5 | fmi, count];
    let mut message = [0; 10];
    // The amber warning lamp on.
    message[..2].copy_from_slice(&[0x04, 0xff]);
    // Oil pressure low; coolant temperature high.
    message[2..6].copy_from_slice(&fault(100, 1, 1));
    message[6..10].copy_from_slice(&fault(110, 0, 2));
    message
}

fn engine() {
    let name = Name::new(true, 0, 0, 0, 0x00, 0, 0, 0x123, 1);
    let mut node: Node<16> = Node::open(&ENGINE_INBOX, controllers().0, name, ENGINE_ADDRESS).unwrap();
    node.start().unwrap();
    let until = uptime_millis() + 2000;
    while node.address().is_none() && uptime_millis() < until {
        node.poll(10, &mut |_| {}).unwrap();
    }
    // Once the tool's listening, so that what it prints is the same each time.
    TOOL_LISTENING.take(Timeout::from_millis(10_000)).unwrap();
    for count in 0..BROADCASTS {
        node.send(3, EEC1, GLOBAL, &eec1(800 + count * 50)).unwrap();
        let next = uptime_millis() + 100;
        while uptime_millis() < next {
            node.poll(10, &mut |_| {}).unwrap();
        }
    }
    node.send_and_wait(6, DM1, GLOBAL, &dm1(), 2000, &mut |_| {}).unwrap();
    ENGINE_DONE.give();
    while !STOP.load(SeqCst) {
        node.poll(20, &mut |_| {}).unwrap();
    }
}

hermes::thread!(ENGINE, stack = 4096, priority = 11, engine);

// The service tool.

fn listen() {
    let name = Name::new(false, 0, 0, 0, 0x81, 0, 0, 0x123, 7);
    let mut node: Node<16> = Node::open(&TOOL_INBOX, controllers().1, name, TOOL_ADDRESS).unwrap();
    node.accept(EEC1).unwrap();
    node.accept(DM1).unwrap();
    node.start().unwrap();
    let until = uptime_millis() + 2000;
    while node.address().is_none() && uptime_millis() < until {
        node.poll(10, &mut |_| {}).unwrap();
    }
    println!("j1939: the tool has address 0x{:02x}", node.address().unwrap_or(0xfe));
    TOOL_LISTENING.give();
    let speeds = core::cell::Cell::new(0);
    let faults = core::cell::Cell::new(false);
    let mut on_message = |message: &Message| match message.pgn {
        EEC1 => {
            let rpm = u32::from(u16::from_le_bytes([message.data[3], message.data[4]])) / 8;
            println!("j1939: EEC1 from 0x{:02x}: engine speed {} rpm", message.source, rpm);
            speeds.set(speeds.get() + 1);
        }
        DM1 => {
            print!(
                "j1939: DM1 from 0x{:02x}, {} bytes:",
                message.source,
                message.data.len()
            );
            for fault in message.data[2..].chunks(4) {
                let spn = u32::from(fault[0]) | u32::from(fault[1]) << 8 | u32::from(fault[2] >> 5) << 16;
                print!(" SPN {} FMI {} x{}", spn, fault[2] & 0x1f, fault[3]);
            }
            println!();
            faults.set(true);
        }
        _ => {}
    };
    let until = uptime_millis() + 10_000;
    while !(faults.get() && speeds.get() >= BROADCASTS) && uptime_millis() < until {
        node.poll(20, &mut on_message).unwrap();
    }
    ENGINE_DONE.take(Timeout::from_millis(10_000)).unwrap();
}

fn key(level: u8, seed: &[u8], out: &mut [u8]) -> usize {
    out[..4].copy_from_slice(&XorAlgorithm::key_for(SECRET, level, seed));
    4
}

fn wrong_key(_level: u8, _seed: &[u8], out: &mut [u8]) -> usize {
    out[..4].copy_from_slice(&[0; 4]);
    4
}

/// The new firmware, made when the image is built.
static FIRMWARE: [u8; IMAGE] = {
    let mut image = [0; IMAGE];
    let mut at = 0;
    while at < IMAGE {
        image[at] = (at * 13 + at / 256) as u8;
        at += 1;
    }
    image
};

fn text(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes).unwrap_or("<not text>")
}

fn diagnose() {
    DIAGNOSTICS_READY.take(Timeout::from_millis(10_000)).unwrap();
    let open = open(&TOOL_CHANNEL, controllers().1, TESTER_ID, ECU_ID);
    let client = Client::new(&open);
    let mut buffer = [0; 32];
    let length = client.read_data(0xf190, &mut buffer).unwrap();
    println!("uds: VIN {}", text(&buffer[..length]));
    let length = client.read_data(0xf195, &mut buffer).unwrap();
    println!("uds: software {}", text(&buffer[..length]));
    println!(
        "uds: writing it in the default session: {:?}",
        client.write_data(0xf195, b"2.0.0")
    );
    client.session(Session::Extended).unwrap();
    println!("uds: extended session");
    println!("uds: a wrong key: {:?}", client.unlock(1, &wrong_key));
    client.unlock(1, &key).unwrap();
    println!("uds: unlocked");
    client.session(Session::Programming).unwrap();
    // A new session locks it again.
    client.unlock(1, &key).unwrap();
    println!("uds: programming session, unlocked");
    let blocks = client.download(FLASH_BASE, &FIRMWARE).unwrap();
    println!("uds: downloaded {} bytes in {} blocks", FIRMWARE.len(), blocks);
    let mut crc = [0; 4];
    client.routine(1, 0x0202, &[], &mut crc).unwrap();
    let crc = u32::from_be_bytes(crc);
    println!(
        "uds: the ECU's CRC is {:08x}, {}",
        crc,
        if crc == hermes::crc::crc32_ieee(&FIRMWARE) {
            "as sent"
        } else {
            "not as sent"
        }
    );
    client.write_data(0xf195, b"2.0.0").unwrap();
    let length = client.read_data(0xf195, &mut buffer).unwrap();
    println!("uds: software now {}", text(&buffer[..length]));
    client.reset(1).unwrap();
    println!("uds: reset");
    let mut status = [0; 4];
    println!(
        "uds: and the session's the default again: {:?}",
        client.routine(1, 0x0202, &[], &mut status).map(|_| ())
    );
    assert_eq!(
        client.routine(1, 0x0202, &[], &mut status),
        Err(Error::Negative(Nrc::ServiceNotSupportedInActiveSession))
    );
}

fn entry() {
    println!("Hermes ECU sample: J1939 and UDS");
    start_bus();
    ENGINE.start();
    listen();
    DIAGNOSTICS.start();
    diagnose();
    STOP.store(true, SeqCst);
    DIAGNOSTICS.join();
    ENGINE.join();
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
