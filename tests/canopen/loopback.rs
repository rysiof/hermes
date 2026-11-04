//! A CANopen node on its own thread, and a master on the test's, both on the loopback controller: NMT, SDO
//! with kcore's client, heartbeats, SYNC and PDOs, an EMCY, and the dictionary stored through the settings
//! subsystem across a reset. Against itself, on every board: python-canopen's the stranger, in `peer.rs`.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::can::{self, Filter, Frame, Id, Mode};
use hermes::canopen::{Event, Inbox, Msg, Node, Options};
use hermes::settings;
use hermes::sync::MsgQueue;
use hermes::time::{Timeout, uptime_millis};
use hermes_drivers::can::CanRef;
use hermes_kcore::can::canopen::sdo::{ClientStep, SdoClient};
use hermes_kcore::storage::Flash;

#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const EDS: &str = include_str!("node.eds");
const ID: u8 = 9;

static INBOX: Inbox = Inbox::new();
/// What the master hears: everything but its own.
static HEARD: MsgQueue<Msg, 64> = MsgQueue::new();
static RPDOS: AtomicU32 = AtomicU32::new(0);
static RESETS: AtomicU32 = AtomicU32::new(0);

fn bus() -> CanRef {
    can::get("loopback0").expect("the overlay has it")
}

fn heard(frame: &Frame, _: usize) {
    if let Id::Standard(id) = frame.id() {
        let _ = HEARD.put(Msg::new(id, frame.bytes()), Timeout::NoWait);
    }
}

fn node_thread() {
    let options = Options {
        storage: true,
        ..Options::DEFAULT
    };
    let mut node: Node = Node::new(&INBOX, bus());
    node.open(EDS, ID, options).unwrap();
    node.start().unwrap();
    loop {
        node.poll(100, &mut |core, event| match event {
            Event::Rpdo(0) => {
                RPDOS.fetch_add(1, SeqCst);
                let outputs = core.read(0x6200, 1).unwrap()[0];
                core.write(0x6000, 1, &[!outputs], uptime_millis()).unwrap();
            }
            Event::Reset(_) => {
                RESETS.fetch_add(1, SeqCst);
            }
            _ => {}
        })
        .unwrap();
    }
}

hermes::thread!(NODE, stack = 49152, priority = 10, node_thread);

fn send(id: u16, data: &[u8]) {
    bus().send(&Frame::data(Id::Standard(id), data).unwrap()).unwrap();
}

/// The next frame with this identifier, passing over others.
fn wait_for(id: u16) -> Msg {
    let until = uptime_millis() + 5000;
    while uptime_millis() < until {
        if let Ok(msg) = HEARD.get(Timeout::from_millis(100))
            && msg.id == id
        {
            return msg;
        }
    }
    panic!("nothing on {id:#x}");
}

fn drain() {
    while HEARD.get(Timeout::NoWait).is_ok() {}
}

fn transfer(client: &mut SdoClient<64>, first: [u8; 8]) -> Result<(), u32> {
    let mut request = first;
    loop {
        drain();
        send(0x600 + u16::from(ID), &request);
        match client.on_response(wait_for(0x580 + u16::from(ID)).bytes()) {
            ClientStep::Send(next) => request = next,
            ClientStep::Done => return Ok(()),
            ClientStep::Aborted(code) => return Err(code),
            ClientStep::Ignored => panic!("an answer to something else"),
        }
    }
}

fn write(index: u16, sub: u8, data: &[u8]) -> Result<(), u32> {
    let mut client = SdoClient::<64>::new();
    let first = client.download(index, sub, data).unwrap();
    transfer(&mut client, first)
}

fn read(index: u16, sub: u8) -> [u8; 64] {
    let mut client = SdoClient::<64>::new();
    let first = client.upload(index, sub);
    transfer(&mut client, first).unwrap();
    let mut out = [0; 64];
    out[..client.value().len()].copy_from_slice(client.value());
    out
}

hermes::ktest! {
    fn a_master_and_a_node_on_one_bus() {
        let mut flash = hermes::flash_map::open("canopen").unwrap();
        let size = flash.geometry().size;
        flash.erase(0, size).unwrap();
        settings::use_nvs("canopen").unwrap();
        let can = bus();
        can.set_mode(Mode::Loopback).unwrap();
        can.add_rx_filter(Filter::all_standard(), heard, 0).unwrap();
        can.start().unwrap();
        NODE.start();
        assert_eq!(wait_for(0x709).bytes(), [0x00], "its boot-up message");

        assert_eq!(&read(0x1018, 1)[..4], &0x4852_4d53u32.to_le_bytes());
        assert_eq!(&read(0x1008, 0)[..15], b"Hermes I/O node", "segmented");
        assert_eq!(write(0x1000, 0, &[0; 4]), Err(0x0601_0002));
        assert_eq!(write(0x2001, 0, &2000u16.to_le_bytes()), Err(0x0609_0031));
        write(0x2002, 0, b"by the loopback").unwrap();
        assert_eq!(&read(0x2002, 0)[..15], b"by the loopback");

        write(0x1017, 0, &50u16.to_le_bytes()).unwrap();
        assert_eq!(wait_for(0x709).bytes(), [0x7f], "pre-operational, by its heartbeat");
        send(0x000, &[0x01, ID]);
        assert_eq!(wait_for(0x709).bytes(), [0x05], "operational");

        // TPDO 2 at each SYNC; RPDO 1 into the outputs, which come back inverted by TPDO 1.
        drain();
        send(0x080, &[]);
        assert_eq!(wait_for(0x289).len, 8);
        send(0x209, &[0x0f]);
        assert_eq!(wait_for(0x189).bytes(), [0xf0]);
        assert_eq!(RPDOS.load(SeqCst), 1);
        send(0x309, &[1, 2]);
        assert_eq!(&wait_for(0x89).bytes()[..3], &[0x10, 0x82, 0x11], "an EMCY for an RPDO too short");

        // Stored, then reset, and kept; then restored, reset, and the default's back.
        write(0x2001, 0, &321u16.to_le_bytes()).unwrap();
        write(0x1010, 1, b"save").unwrap();
        write(0x2001, 0, &5u16.to_le_bytes()).unwrap();
        send(0x000, &[0x81, ID]);
        while wait_for(0x709).bytes() != [0x00] {}
        assert_eq!(&read(0x2001, 0)[..2], &321u16.to_le_bytes());
        assert_eq!(&read(0x2002, 0)[..15], b"by the loopback");
        write(0x1011, 1, b"load").unwrap();
        send(0x000, &[0x81, ID]);
        while wait_for(0x709).bytes() != [0x00] {}
        assert_eq!(&read(0x2001, 0)[..2], &100u16.to_le_bytes());
        assert_eq!(&read(0x2002, 0)[..7], b"unnamed");
        assert_eq!(RESETS.load(SeqCst), 2);
    }
}

hermes::ktest_main!("canopen_loopback");
