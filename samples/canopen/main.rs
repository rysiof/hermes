//! A CANopen I/O node and the controller that runs it: a PLC's view of a remote I/O module. The node's
//! dictionary is its EDS, `node.eds`, and its application loops its outputs back to its inputs and sums a
//! setpoint and an offset. The PLC reads its identity by SDO, sets its heartbeat, starts it by NMT, drives
//! it with SYNC and RPDOs and reads its TPDOs, sees an EMCY, and stores a parameter that outlasts a reset.
//!
//! On every board the bus is the loopback controller, which hears itself. Where a machine has two
//! controllers on one of QEMU's buses, the node is on one and the PLC on the other: Versal's CANFD in classic
//! mode, the ZynqMP's Xilinx CAN, and two Kvaser PCIcans on `q35` and `virt`.
//!
//!     bazel run //samples/canopen:canopen_kvaser_q35_qemu_x86_64
#![no_std]
#![no_main]

use hermes::can::{self, Filter, Frame, Id, Mode};
use hermes::canopen::{Event, Inbox, Msg, Node, Options};
use hermes::sync::MsgQueue;
use hermes::time::{Timeout, uptime_millis};
use hermes::{ExitCode, println, settings};
use hermes_drivers::can::CanRef;
use hermes_kcore::can::canopen::sdo::{ClientStep, SdoClient};
use hermes_kcore::storage::Flash;

const EDS: &str = include_str!("node.eds");
const NODE: u8 = 5;

static INBOX: Inbox = Inbox::new();
static HEARD: MsgQueue<Msg, 64> = MsgQueue::new();

/// The node's controller and the PLC's, which are the same where there's only the loopback one.
fn controllers() -> (CanRef, CanRef) {
    match (can::get("can0"), can::get("can1")) {
        (Some(node), Some(plc)) => (node, plc),
        _ => {
            let loopback = can::get("loopback0").expect("the overlay has one or the other");
            (loopback, loopback)
        }
    }
}

fn heard(frame: &Frame, _: usize) {
    if let Id::Standard(id) = frame.id() {
        let _ = HEARD.put(Msg::new(id, frame.bytes()), Timeout::NoWait);
    }
}

/// The I/O module: its node, and what its application does with what comes.
fn io_module() {
    let options = Options {
        storage: true,
        ..Options::DEFAULT
    };
    let mut node: Node = Node::new(&INBOX, controllers().0);
    node.open(EDS, NODE, options).unwrap();
    node.start().unwrap();
    loop {
        node.poll(100, &mut |core, event| {
            let now = uptime_millis();
            match event {
                Event::Rpdo(0) => {
                    let outputs = core.read(0x6200, 1).unwrap()[0];
                    core.write(0x6000, 1, &[outputs], now).unwrap();
                }
                Event::Rpdo(1) => {
                    let setpoint = u16::from_le_bytes(core.read(0x2100, 0).unwrap().try_into().unwrap());
                    let offset = i32::from_le_bytes(core.read(0x2101, 0).unwrap().try_into().unwrap());
                    let sum = (i64::from(setpoint) + i64::from(offset)) as u32;
                    core.write(0x2200, 0, &sum.to_le_bytes(), now).unwrap();
                }
                Event::Sync(_) => {
                    let count = u32::from_le_bytes(core.read(0x2000, 0).unwrap().try_into().unwrap());
                    core.write(0x2000, 0, &(count + 1).to_le_bytes(), now).unwrap();
                }
                _ => {}
            }
        })
        .unwrap();
    }
}

hermes::thread!(IO_MODULE, stack = 49152, priority = 10, io_module);

fn send(id: u16, data: &[u8]) {
    controllers()
        .1
        .send(&Frame::data(Id::Standard(id), data).unwrap())
        .unwrap();
}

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

/// An SDO transfer by the PLC, to the end.
fn transfer(client: &mut SdoClient<64>, first: [u8; 8]) -> Result<(), u32> {
    let mut request = first;
    loop {
        drain();
        send(0x600 + u16::from(NODE), &request);
        match client.on_response(wait_for(0x580 + u16::from(NODE)).bytes()) {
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

fn read_u32(index: u16, sub: u8) -> u32 {
    let mut client = SdoClient::<64>::new();
    let first = client.upload(index, sub);
    transfer(&mut client, first).unwrap();
    let mut word = [0; 4];
    let value = client.value();
    word[..value.len().min(4)].copy_from_slice(&value[..value.len().min(4)]);
    u32::from_le_bytes(word)
}

fn read_text(index: u16, sub: u8, out: &mut [u8; 64]) -> &str {
    let mut client = SdoClient::<64>::new();
    let first = client.upload(index, sub);
    transfer(&mut client, first).unwrap();
    let length = client.value().len();
    out[..length].copy_from_slice(client.value());
    core::str::from_utf8(&out[..length]).unwrap_or("?")
}

fn booted() {
    while wait_for(0x700 + u16::from(NODE)).bytes() != [0] {}
}

fn entry() {
    println!("Hermes CANopen sample: an I/O module and its PLC");
    let mut flash = hermes::flash_map::open("canopen").unwrap();
    let size = flash.geometry().size;
    flash.erase(0, size).unwrap();
    settings::use_nvs("canopen").unwrap();
    let (node, plc) = controllers();
    let two = can::get("can1").is_some();
    let both = [node, plc];
    let each = if two { &both[..] } else { &both[..1] };
    for controller in each {
        controller
            .set_mode(if two { Mode::Normal } else { Mode::Loopback })
            .unwrap();
        controller.set_bitrate(500_000).unwrap();
    }
    plc.add_rx_filter(Filter::all_standard(), heard, 0).unwrap();
    for controller in each {
        controller.start().unwrap();
    }
    println!(
        "bus: {}",
        if two {
            "two controllers"
        } else {
            "one loopback controller"
        }
    );
    IO_MODULE.start();
    booted();
    println!("nmt: node {NODE} booted");

    let mut text = [0; 64];
    println!("sdo: device name \"{}\"", read_text(0x1008, 0, &mut text));
    println!(
        "sdo: vendor {:#010x}, product {}, serial {:#010x}",
        read_u32(0x1018, 1),
        read_u32(0x1018, 2),
        read_u32(0x1018, 4)
    );
    println!(
        "sdo: writing the device type: abort {:#010x}",
        write(0x1000, 0, &[0; 4]).unwrap_err()
    );
    println!(
        "sdo: parameter past its limit: abort {:#010x}",
        write(0x2001, 0, &5000u16.to_le_bytes()).unwrap_err()
    );

    write(0x1017, 0, &100u16.to_le_bytes()).unwrap();
    println!("nmt: heartbeat {:#04x}", wait_for(0x705).data[0]);
    send(0x000, &[0x01, NODE]);
    while wait_for(0x705).data[0] != 0x05 {}
    println!("nmt: heartbeat 0x05, operational");

    // A setpoint and an offset by RPDO 2, outputs by RPDO 1; then SYNC, and TPDO 2 has the sum.
    send(0x305, &[0xe8, 0x03, 0xfe, 0xff, 0xff, 0xff]);
    for cycle in 1..=3u8 {
        drain();
        send(0x205, &[cycle * 0x11]);
        let inputs = wait_for(0x185).data[0];
        send(0x080, &[]);
        let tpdo = wait_for(0x285);
        let counter = u32::from_le_bytes(tpdo.data[..4].try_into().unwrap());
        let sum = u32::from_le_bytes(tpdo.data[4..].try_into().unwrap());
        println!(
            "cycle {cycle}: outputs {:#04x}, inputs {inputs:#04x}, counter {counter}, sum {sum}",
            cycle * 0x11
        );
    }
    send(0x305, &[1, 2]);
    let emcy = wait_for(0x85);
    println!(
        "emcy: {:#06x}, error register {:#04x}",
        u16::from_le_bytes([emcy.data[0], emcy.data[1]]),
        emcy.data[2]
    );

    write(0x2001, 0, &321u16.to_le_bytes()).unwrap();
    write(0x1010, 1, b"save").unwrap();
    write(0x2001, 0, &7u16.to_le_bytes()).unwrap();
    send(0x000, &[0x81, NODE]);
    booted();
    println!("storage: parameter {} after a reset", read_u32(0x2001, 0));
    write(0x1011, 1, b"load").unwrap();
    send(0x000, &[0x81, NODE]);
    booted();
    println!("storage: restored, parameter {} after a reset", read_u32(0x2001, 0));
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
