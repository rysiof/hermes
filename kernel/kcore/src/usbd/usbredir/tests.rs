//! The bridge against a guest written here from the protocol's document, saying what QEMU's `usb-redir`
//! was seen to say: its hello offering every capability, two resets, the descriptors, then
//! SET_CONFIGURATION by the protocol's own packet.

use super::*;
use crate::usb::Speed;
use crate::usbd::cdc_acm::CdcAcm;
use crate::usbd::hid::Keyboard;
use crate::usbd::loopback::Loopback;
use crate::usbd::msc::{Msc, RamDisk};
use crate::usbd::{Class, Device, Identity};
use std::vec;
use std::vec::Vec;

#[derive(Default)]
struct Wire(Vec<u8>);

impl Sink for Wire {
    fn send(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }
}

/// A packet as the guest sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Packet {
    kind: u32,
    id: u64,
    body: Vec<u8>,
}

/// The guest: QEMU's side, with 64-bit ids once both hellos are out.
struct Guest {
    wire: Wire,
    /// The bridge's bytes not yet read as packets.
    read: usize,
    hello_seen: bool,
}

impl Guest {
    fn new() -> Self {
        Self {
            wire: Wire::default(),
            read: 0,
            hello_seen: false,
        }
    }

    fn packet(kind: u32, id: u64, body: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(body);
        bytes
    }

    fn hello(caps: u32) -> Vec<u8> {
        let mut body = vec![0u8; 64];
        body[..27].copy_from_slice(b"qemu usb-redir guest 10.1.5");
        body.extend_from_slice(&caps.to_le_bytes());
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&HELLO.to_le_bytes());
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&body);
        bytes
    }

    /// What the bridge has said since last asked.
    fn take(&mut self) -> Vec<Packet> {
        let mut packets = Vec::new();
        let bytes = &self.wire.0;
        while self.read < bytes.len() {
            let header = if self.hello_seen { 16 } else { 12 };
            let at = self.read;
            let kind = le32(bytes, at);
            let length = le32(bytes, at + 4) as usize;
            let id = if header == 16 {
                u64::from_le_bytes(bytes[at + 8..at + 16].try_into().unwrap())
            } else {
                u64::from(le32(bytes, at + 8))
            };
            packets.push(Packet {
                kind,
                id,
                body: bytes[at + header..at + header + length].to_vec(),
            });
            self.read = at + header + length;
            if kind == HELLO {
                self.hello_seen = true;
            }
        }
        packets
    }
}

fn control(id: u64, request_type: u8, request: u8, value: u16, index: u16, length: u16, data: &[u8]) -> Vec<u8> {
    let mut body = vec![0, request, request_type, 0];
    body.extend_from_slice(&value.to_le_bytes());
    body.extend_from_slice(&index.to_le_bytes());
    body.extend_from_slice(&length.to_le_bytes());
    body.extend_from_slice(data);
    Guest::packet(CONTROL_PACKET, id, &body)
}

fn bulk(id: u64, endpoint: u8, length: u32, data: &[u8]) -> Vec<u8> {
    let mut body = vec![endpoint, 0];
    body.extend_from_slice(&(length as u16).to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&((length >> 16) as u16).to_le_bytes());
    body.extend_from_slice(data);
    Guest::packet(BULK_PACKET, id, &body)
}

/// A device with its classes and a bridge, for a guest to talk to.
struct Bench<C: Class, const N: usize> {
    device: Device,
    class: C,
    bridge: Bridge<N>,
    guest: Guest,
    /// What the guest sent that the bridge hasn't yet taken.
    unread: Vec<u8>,
}

impl<C: Class, const N: usize> Bench<C, N> {
    fn new(mut class: C, product: &'static str) -> Self {
        let device = Device::new(Identity::zephyr(5, product), Speed::High, &mut [&mut class]).unwrap();
        let mut bench = Self {
            device,
            class,
            bridge: Bridge::new(),
            guest: Guest::new(),
            unread: Vec::new(),
        };
        bench.bridge.start(&mut bench.guest.wire);
        bench
    }

    fn send(&mut self, bytes: &[u8]) {
        self.unread.extend_from_slice(bytes);
        self.pump();
    }

    fn pump(&mut self) {
        let mut classes: [&mut dyn Class; 1] = [&mut self.class];
        let used = self
            .bridge
            .receive(&mut self.device, &mut classes, &self.unread, &mut self.guest.wire);
        self.unread.drain(..used);
    }

    fn poll(&mut self) {
        let mut classes: [&mut dyn Class; 1] = [&mut self.class];
        self.bridge.poll(&mut self.device, &mut classes, &mut self.guest.wire);
        self.pump();
    }

    /// The hello both ways, the device described, two resets and its descriptors read, and configured.
    fn plugged_in(&mut self) -> Vec<Packet> {
        self.send(&Guest::hello(0xff));
        let mut said = self.guest.take();
        self.send(&Guest::packet(RESET, 0, &[]));
        self.send(&Guest::packet(RESET, 0, &[]));
        self.send(&control(10, 0x80, 6, 0x0100, 0, 18, &[]));
        self.send(&Guest::packet(SET_CONFIGURATION, 11, &[1]));
        said.extend(self.guest.take());
        said
    }
}

#[test]
fn hello_then_the_device_is_described_and_connected() {
    let mut bench: Bench<CdcAcm<64, 64>, 1024> = Bench::new(CdcAcm::new(), "ACM");
    let said = bench.guest.take();
    assert_eq!(said.len(), 1);
    assert_eq!((said[0].kind, said[0].id, said[0].body.len()), (HELLO, 0, 68));
    assert_eq!(&said[0].body[..VERSION.len()], VERSION);
    assert_eq!(le32(&said[0].body, 64), CAPS);
    // Nothing more until the guest's hello, as its capabilities decide how the rest is said.
    bench.send(&Guest::hello(0xff));
    let said = bench.guest.take();
    let kinds: Vec<u32> = said.iter().map(|p| p.kind).collect();
    assert_eq!(kinds, [EP_INFO, INTERFACE_INFO, DEVICE_CONNECT]);
    // With max_packet_size: 32 types, intervals and interfaces, and 32 sizes.
    let ep_info = &said[0].body;
    assert_eq!(ep_info.len(), 32 * 3 + 64);
    // EP0 both ways; before a configuration, alternate setting 0's endpoints are said anyway.
    assert_eq!((ep_info[0], ep_info[16]), (0, 0));
    assert_eq!((ep_info[1], ep_info[18], ep_info[17]), (2, 2, 3));
    assert_eq!((ep_info[64 + 1], ep_info[64 + 17]), (1, 0));
    assert_eq!(le16(ep_info, 96 + 2 * 18), 512);
    assert_eq!(le16(ep_info, 96 + 2 * 17), 16);
    let interfaces = &said[1].body;
    assert_eq!(le32(interfaces, 0), 2);
    assert_eq!(
        (interfaces[4], interfaces[5], interfaces[36], interfaces[37]),
        (0, 1, 2, 0x0a)
    );
    let connect = &said[2].body;
    assert_eq!(connect, &[SPEED_HIGH, 0xef, 2, 1, 0xe3, 0x2f, 5, 0, 0, 1]);
    assert!(bench.bridge.is_connected());
}

#[test]
fn a_guest_without_the_capabilities_is_spoken_to_in_the_old_way() {
    let mut bench: Bench<CdcAcm<64, 64>, 1024> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    bench.send(&Guest::hello(0));
    // 32-bit ids, an ep_info with no sizes, a connect with no version.
    let bytes = &bench.guest.wire.0[80..];
    assert_eq!(le32(bytes, 0), EP_INFO);
    assert_eq!(le32(bytes, 4), 96);
    let connect = &bytes[12 + 96..];
    let connect = &connect[12 + 4 + 128..];
    assert_eq!((le32(connect, 0), le32(connect, 4)), (DEVICE_CONNECT, 8));
}

#[test]
fn a_guest_enumerates_and_configures_through_the_protocol() {
    let mut bench: Bench<CdcAcm<64, 64>, 1024> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    let said = bench.plugged_in();
    assert_eq!(bench.bridge.counts().resets, 2);
    let reply = said.iter().find(|p| p.id == 10).unwrap();
    assert_eq!(reply.kind, CONTROL_PACKET);
    // Status 0, 18 bytes, and the device's descriptor after the header.
    assert_eq!((reply.body[3], le16(&reply.body, 8)), (SUCCESS, 18));
    assert_eq!(&reply.body[10..14], &[18, 1, 0x01, 0x02]);
    // After SET_CONFIGURATION: what's there now, then its status.
    let tail: Vec<u32> = said.iter().rev().take(3).map(|p| p.kind).collect();
    assert_eq!(tail, [CONFIGURATION_STATUS, INTERFACE_INFO, EP_INFO]);
    assert_eq!(said.last().unwrap().body, [SUCCESS, 1]);
    assert_eq!(said.last().unwrap().id, 11);
    assert!(bench.device.is_configured() && bench.class.is_configured());
    // A configuration that isn't there.
    bench.send(&Guest::packet(SET_CONFIGURATION, 12, &[3]));
    let said = bench.guest.take();
    assert_eq!(said.last().unwrap().body, [STALL, 1]);
    // A request the device refuses, and one with data.
    bench.send(&control(13, 0x80, 6, 0x4400, 0, 9, &[]));
    assert_eq!(bench.guest.take()[0].body[3], STALL);
    let coding = [0x00, 0xc2, 0x01, 0x00, 0, 0, 8];
    bench.send(&control(14, 0x21, 0x20, 0, 0, 7, &coding));
    let said = bench.guest.take();
    assert_eq!(
        (said[0].body[3], le16(&said[0].body, 8), said[0].body.len()),
        (SUCCESS, 7, 10)
    );
    assert_eq!(bench.class.line_coding().baud, 115_200);
    bench.send(&Guest::packet(GET_CONFIGURATION, 15, &[]));
    assert_eq!(bench.guest.take()[0].body, [SUCCESS, 1]);
}

#[test]
fn bulk_both_ways_and_an_in_kept_until_there_is_data() {
    let mut bench: Bench<CdcAcm<1024, 1024>, 4096> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    bench.plugged_in();
    bench.send(&bulk(20, 0x01, 5, b"hello"));
    let said = bench.guest.take();
    assert_eq!(
        (said[0].kind, said[0].id, said[0].body[1], le16(&said[0].body, 2)),
        (BULK_PACKET, 20, SUCCESS, 5)
    );
    assert_eq!(said[0].body.len(), 10);
    let mut read = [0u8; 16];
    assert_eq!(bench.class.read(&mut read), 5);
    // The host waits on its IN endpoint: nothing until there's something.
    bench.send(&bulk(21, 0x82, 512, &[]));
    assert!(bench.guest.take().is_empty());
    bench.class.write(b"abc");
    bench.poll();
    let said = bench.guest.take();
    assert_eq!((said[0].id, said[0].body[1], le16(&said[0].body, 2)), (21, SUCCESS, 3));
    assert_eq!(&said[0].body[10..], b"abc");
    // 1000 bytes are a transfer of two packets, the second short.
    bench.class.write(&[7; 600]);
    bench.send(&bulk(22, 0x82, 4096, &[]));
    let said = bench.guest.take();
    assert_eq!((said[0].id, le16(&said[0].body, 2)), (22, 600));
    // Exactly a packet, then a zero-length one ends it as CDC ACM sends.
    bench.class.write(&[8; 512]);
    bench.send(&bulk(23, 0x82, 4096, &[]));
    let said = bench.guest.take();
    assert_eq!((said[0].id, le16(&said[0].body, 2)), (23, 512));
    assert_eq!(bench.bridge.counts().bulk_in, 3);
}

#[test]
fn more_ins_than_there_is_room_for_never_stop_the_out_behind_them() {
    // Linux's cdc_acm keeps 16 reads waiting, usbnet 60; this bridge has room for 8. None may be answered
    // out of turn, not even refused, or QEMU's USB core asserts; and the OUT behind them, which an echo's
    // answers wait for, has to be read.
    let mut bench: Bench<CdcAcm<1024, 1024>, 4096> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    bench.plugged_in();
    let mut many = Vec::new();
    for id in 100..112u64 {
        many.extend(bulk(id, 0x82, 512, &[]));
    }
    many.extend(bulk(200, 0x01, 2, b"hi"));
    bench.send(&many);
    assert!(!bench.bridge.is_holding());
    assert!(bench.unread.is_empty());
    let mut answered: Vec<(u64, u8, u16)> = bench
        .guest
        .take()
        .iter()
        .map(|packet| (packet.id, packet.body[1], le16(&packet.body, 2)))
        .collect();
    // The four oldest answered with nothing, in order, to make room, and the OUT taken.
    assert_eq!(
        &answered[..4],
        &[
            (100, SUCCESS, 0),
            (101, SUCCESS, 0),
            (102, SUCCESS, 0),
            (103, SUCCESS, 0)
        ]
    );
    assert_eq!(answered[4], (200, SUCCESS, 2));
    assert_eq!(bench.bridge.counts().emptied, 4);
    assert_eq!(bench.bridge.counts().refused, 0);
    let mut read = [0u8; 8];
    assert_eq!(bench.class.read(&mut read), 2);
    // The rest answered as the device has data, still in order.
    for round in 0..8u8 {
        bench.class.write(&[round; 3]);
        bench.poll();
        for packet in bench.guest.take() {
            answered.push((packet.id, packet.body[1], le16(&packet.body, 2)));
        }
    }
    let ins: Vec<u64> = answered
        .iter()
        .filter(|answer| answer.0 < 200)
        .map(|answer| answer.0)
        .collect();
    assert_eq!(ins, (100..112).collect::<Vec<_>>());
    // An IN to an endpoint with none waiting, when every slot's another's, is refused: it's the first of its own.
    let mut bench: Bench<CdcAcm<1024, 1024>, 4096> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    bench.plugged_in();
    let mut many = Vec::new();
    for id in 300..308u64 {
        many.extend(bulk(id, 0x82, 512, &[]));
    }
    many.extend(Guest::packet(INTERRUPT_PACKET, 400, &[0x81, 0, 16, 0]));
    bench.send(&many);
    let said = bench.guest.take();
    assert_eq!((said.len(), said[0].id, said[0].body[1]), (1, 400, INVAL));
    assert_eq!(bench.bridge.counts().emptied, 0);
    assert!(bench.bridge.ins_waiting());
    bench.class.write(&[1; 8]);
    for _ in 0..8 {
        bench.class.write(&[1; 8]);
        bench.poll();
    }
    assert!(!bench.bridge.ins_waiting());
}

#[test]
fn an_out_the_device_has_no_room_for_holds_the_guest_back() {
    // Room for one packet of 512 at a time.
    let mut bench: Bench<CdcAcm<512, 64>, 4096> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    bench.plugged_in();
    let data: Vec<u8> = (0..1500u32).map(|i| i as u8).collect();
    // The OUT, then a control request behind it.
    let mut both = bulk(30, 0x01, 1500, &data);
    both.extend(control(31, 0x80, 0, 0, 0, 2, &[]));
    bench.send(&both);
    assert!(bench.guest.take().is_empty());
    assert!(!bench.unread.is_empty());
    let mut got = Vec::new();
    for _ in 0..20 {
        let mut chunk = [0u8; 128];
        let length = bench.class.read(&mut chunk);
        got.extend_from_slice(&chunk[..length]);
        bench.poll();
    }
    assert_eq!(got, data);
    let said = bench.guest.take();
    assert_eq!(
        (said[0].id, said[0].body[1], le16(&said[0].body, 2)),
        (30, SUCCESS, 1500)
    );
    // And then what was behind it.
    assert_eq!((said[1].id, said[1].kind), (31, CONTROL_PACKET));
    assert!(bench.unread.is_empty());
}

#[test]
fn a_waiting_in_is_cancelled() {
    let mut bench: Bench<CdcAcm<64, 64>, 1024> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    bench.plugged_in();
    bench.send(&bulk(40, 0x82, 512, &[]));
    bench.send(&Guest::packet(CANCEL_DATA_PACKET, 40, &[]));
    let said = bench.guest.take();
    assert_eq!(
        (said[0].kind, said[0].id, said[0].body[1], le16(&said[0].body, 2)),
        (BULK_PACKET, 40, CANCELLED, 0)
    );
    // Answered once: data written now waits for the next.
    bench.class.write(b"later");
    bench.poll();
    assert!(bench.guest.take().is_empty());
    // Cancelling what's already answered does nothing.
    bench.send(&bulk(41, 0x82, 512, &[]));
    bench.send(&Guest::packet(CANCEL_DATA_PACKET, 41, &[]));
    let said = bench.guest.take();
    assert_eq!(
        (said.len(), said[0].body[1], &said[0].body[10..]),
        (1, SUCCESS, &b"later"[..])
    );
    assert_eq!(bench.bridge.counts().cancelled, 1);
}

#[test]
fn interrupt_in_is_polled_once_asked_and_sent_as_it_comes() {
    let mut bench: Bench<Keyboard<4>, 1024> = Bench::new(Keyboard::new(), "Keyboard");
    bench.guest.take();
    bench.plugged_in();
    bench.send(&Guest::packet(START_INTERRUPT_RECEIVING, 0, &[0x81]));
    assert_eq!(bench.guest.take()[0].body, [SUCCESS, 0x81]);
    bench.class.submit([2, 0, 4, 0, 0, 0, 0, 0]);
    bench.class.submit([0; 8]);
    bench.poll();
    let said = bench.guest.take();
    assert_eq!(said.len(), 2);
    assert_eq!((said[0].kind, said[0].id, said[1].id), (INTERRUPT_PACKET, 0, 1));
    assert_eq!(&said[0].body, &[0x81, SUCCESS, 8, 0, 2, 0, 4, 0, 0, 0, 0, 0]);
    // Not an interrupt endpoint.
    bench.send(&Guest::packet(START_INTERRUPT_RECEIVING, 0, &[0x82]));
    assert_eq!(bench.guest.take()[0].body, [INVAL, 0x82]);
    bench.send(&Guest::packet(STOP_INTERRUPT_RECEIVING, 0, &[0x81]));
    bench.guest.take();
    bench.class.submit([0; 8]);
    bench.poll();
    assert!(bench.guest.take().is_empty());
}

#[test]
fn an_interrupt_endpoint_that_always_has_something_gives_a_few_packets_a_poll() {
    // The loopback's interrupt IN never NAKs: a poll that took all it had would never end.
    let mut bench: Bench<Loopback<64>, 1024> = Bench::new(Loopback::new(), "Loopback");
    bench.guest.take();
    bench.plugged_in();
    bench.send(&Guest::packet(SET_ALT_SETTING, 1, &[0, 1]));
    bench.guest.take();
    bench.send(&Guest::packet(START_INTERRUPT_RECEIVING, 2, &[0x82]));
    assert_eq!(bench.guest.take()[0].body, [SUCCESS, 0x82]);
    bench.poll();
    let said = bench.guest.take();
    assert!(!said.is_empty() && said.len() <= INTERRUPT_PER_POLL, "{}", said.len());
    bench.poll();
    assert!(bench.guest.take().len() <= INTERRUPT_PER_POLL);
}

#[test]
fn a_halted_endpoint_answers_stall_and_what_is_absent_is_refused() {
    let msc = Msc::new(RamDisk::<8>::new(), *b"Hermes  ", *b"RAM disk        ");
    let mut bench: Bench<Msc<RamDisk<8>>, 1024> = Bench::new(msc, "Disk");
    bench.guest.take();
    bench.plugged_in();
    // A CBW one byte short halts both endpoints.
    bench.send(&bulk(50, 0x01, 30, &[0; 30]));
    assert_eq!(bench.guest.take()[0].body[1], STALL);
    bench.send(&bulk(51, 0x81, 13, &[]));
    assert_eq!(bench.guest.take()[0].body[1], STALL);
    // Endpoints that aren't there, or aren't bulk.
    bench.send(&bulk(52, 0x83, 13, &[]));
    assert_eq!(bench.guest.take()[0].body[1], INVAL);
    let mut interrupt = vec![0x81, 0, 1, 0];
    interrupt.push(0);
    bench.send(&Guest::packet(INTERRUPT_PACKET, 53, &interrupt));
    assert_eq!(bench.guest.take()[0].body[1], INVAL);
    bench.send(&Guest::packet(START_ISO_STREAM, 54, &[0x81, 8, 4]));
    assert_eq!(bench.guest.take()[0].body, [INVAL, 0x81]);
    bench.send(&Guest::packet(ALLOC_BULK_STREAMS, 55, &[6, 0, 0, 0, 4, 0, 0, 0]));
    assert_eq!(bench.guest.take()[0].body, [6, 0, 0, 0, 0, 0, 0, 0, INVAL]);
}

#[test]
fn a_packet_too_long_to_keep_is_refused_and_passed_over() {
    let mut bench: Bench<CdcAcm<1024, 64>, 256> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    bench.plugged_in();
    let mut both = bulk(60, 0x01, 600, &[1; 600]);
    both.extend(bulk(61, 0x01, 3, b"yes"));
    bench.send(&both);
    let said = bench.guest.take();
    assert_eq!((said[0].id, said[0].body[1], le16(&said[0].body, 2)), (60, INVAL, 0));
    assert_eq!((said[1].id, said[1].body[1]), (61, SUCCESS));
    let mut read = [0u8; 8];
    assert_eq!(bench.class.read(&mut read), 3);
    assert_eq!(bench.bridge.counts().refused, 1);
}

#[test]
fn bytes_may_come_one_at_a_time() {
    let mut bench: Bench<CdcAcm<64, 64>, 1024> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    let mut stream = Guest::hello(0xff);
    stream.extend(Guest::packet(RESET, 0, &[]));
    stream.extend(control(70, 0x80, 6, 0x0300, 0, 4, &[]));
    stream.extend(Guest::packet(SET_CONFIGURATION, 71, &[1]));
    stream.extend(bulk(72, 0x01, 2, b"ok"));
    for byte in stream {
        bench.send(&[byte]);
    }
    let said = bench.guest.take();
    let strings = said.iter().find(|p| p.id == 70).unwrap();
    assert_eq!(&strings.body[10..], &[4, 3, 9, 4]);
    assert_eq!(said.last().unwrap().id, 72);
    assert_eq!(bench.class.readable(), 2);
}

#[test]
fn alternate_settings_through_the_protocol() {
    let mut bench: Bench<CdcAcm<64, 64>, 1024> = Bench::new(CdcAcm::new(), "ACM");
    bench.guest.take();
    bench.plugged_in();
    bench.send(&Guest::packet(GET_ALT_SETTING, 80, &[1]));
    assert_eq!(bench.guest.take()[0].body, [SUCCESS, 1, 0]);
    // CDC ACM's interfaces have one setting each.
    bench.send(&Guest::packet(SET_ALT_SETTING, 81, &[1, 1]));
    let said = bench.guest.take();
    let kinds: Vec<u32> = said.iter().map(|p| p.kind).collect();
    assert_eq!(kinds, [EP_INFO, INTERFACE_INFO, ALT_SETTING_STATUS]);
    assert_eq!(said[2].body, [STALL, 1, 0]);
}

/// A class whose interface's second setting has a bulk pair and whose first has none, as CDC ECM's data
/// interface is.
struct Settings {
    alternate: u8,
}

const SETTINGS_ENDPOINTS: [crate::usbd::EndpointSpec; 2] = [
    crate::usbd::EndpointSpec::bulk(true),
    crate::usbd::EndpointSpec::bulk(false),
];

impl Class for Settings {
    fn interfaces(&self) -> u8 {
        1
    }
    fn endpoints(&self) -> &[crate::usbd::EndpointSpec] {
        &SETTINGS_ENDPOINTS
    }
    fn descriptors(&self, out: &mut crate::usbd::Writer<'_>) {
        out.interface(0, 0, 0, (0xff, 0, 0), 0);
        out.interface(0, 1, 2, (0xff, 1, 0), 0);
        out.endpoint(0);
        out.endpoint(1);
    }
    fn alternates(&self, _interface: u8) -> u8 {
        2
    }
    fn set_alternate(&mut self, _interface: u8, alternate: u8) {
        self.alternate = alternate;
    }
}

#[test]
fn only_the_present_settings_endpoints_are_said() {
    let mut bench: Bench<Settings, 1024> = Bench::new(Settings { alternate: 0 }, "Settings");
    let said = bench.plugged_in();
    let ep_info = &said.iter().rev().find(|p| p.kind == EP_INFO).unwrap().body;
    // Setting 0: EP0 alone, and its interface's class is setting 0's.
    assert_eq!((ep_info[1], ep_info[17]), (255, 255));
    let interfaces = &said.iter().rev().find(|p| p.kind == INTERFACE_INFO).unwrap().body;
    assert_eq!((le32(interfaces, 0), interfaces[68]), (1, 0));
    bench.send(&Guest::packet(SET_ALT_SETTING, 90, &[0, 1]));
    let said = bench.guest.take();
    assert_eq!(said.last().unwrap().body, [SUCCESS, 0, 1]);
    assert_eq!(bench.class.alternate, 1);
    let ep_info = &said[0].body;
    assert_eq!((ep_info[1], ep_info[17]), (2, 2));
    assert_eq!(said[1].body[68], 1);
}

#[test]
fn the_ring_is_filled_no_further_than_its_room_and_the_rest_left_in_the_uart() {
    let sent: Vec<u8> = (0..100u32).map(|i| i as u8).collect();
    let mut fifo = sent.clone();
    let mut ring = crate::buf::ring_buffer::RingBuffer::<64>::new();
    let mut take = |chunk: &mut [u8]| {
        let count = chunk.len().min(fifo.len());
        chunk[..count].copy_from_slice(&fifo[..count]);
        fifo.drain(..count);
        count
    };
    let filled = fill_ring(&mut ring, &mut take);
    assert_eq!(
        filled,
        Filled {
            moved: 64,
            lost: 0,
            full: true
        }
    );
    let mut got = [0u8; 100];
    assert_eq!(ring.get(&mut got[..64]), 64);
    // What wasn't taken waited, and comes now.
    let filled = fill_ring(&mut ring, &mut take);
    assert_eq!(
        filled,
        Filled {
            moved: 36,
            lost: 0,
            full: false
        }
    );
    assert_eq!(ring.get(&mut got[64..]), 36);
    assert_eq!(&got[..], &sent[..]);
}

/// A UART as the AN385's CMSDK is: bytes held until read, and an interrupt only for one that arrives while
/// its receive interrupt's on, never for one already there when it's turned on.
struct Cmsdk {
    held: Vec<u8>,
    interrupt_on: bool,
    interrupts: usize,
}

impl Cmsdk {
    /// Bytes from the far end, which wait in the UART until they're read.
    fn arrive(&mut self, bytes: &[u8]) {
        self.held.extend_from_slice(bytes);
        if self.interrupt_on {
            self.interrupts += 1;
        }
    }
}

impl Receiver for Cmsdk {
    fn read(&mut self, chunk: &mut [u8]) -> usize {
        let count = chunk.len().min(self.held.len());
        chunk[..count].copy_from_slice(&self.held[..count]);
        self.held.drain(..count);
        count
    }

    fn interrupt(&mut self, on: bool) {
        self.interrupt_on = on;
    }
}

#[test]
fn a_full_ring_holds_the_uart_back_and_letting_it_go_takes_what_waited() {
    let mut receive = Receive::<16>::new();
    let mut uart = Cmsdk {
        held: Vec::new(),
        interrupt_on: true,
        interrupts: 0,
    };
    let sent: Vec<u8> = (0..40u8).collect();
    uart.arrive(&sent);
    // The interrupt: 16 taken, the rest left in the UART, and its interrupt off.
    assert_eq!(
        receive.drain(&mut uart),
        Filled {
            moved: 16,
            lost: 0,
            full: true
        }
    );
    assert!(receive.is_paused() && !uart.interrupt_on);
    assert_eq!(uart.held.len(), 24);
    // Nothing comes of a resume with no room made.
    assert_eq!(receive.resume(&mut uart), Filled::default());
    let mut got = Vec::new();
    let mut chunk = [0u8; 10];
    let count = receive.ring.get(&mut chunk);
    got.extend_from_slice(&chunk[..count]);
    // Let go: the interrupt's on again, and what waited is taken now, as no interrupt will come for it.
    let interrupts = uart.interrupts;
    assert_eq!(
        receive.resume(&mut uart),
        Filled {
            moved: 10,
            lost: 0,
            full: true
        }
    );
    assert_eq!(uart.interrupts, interrupts);
    assert!(receive.is_paused() && !uart.interrupt_on);
    while got.len() < sent.len() {
        let count = receive.ring.get(&mut chunk);
        got.extend_from_slice(&chunk[..count]);
        receive.resume(&mut uart);
    }
    assert_eq!(got, sent);
    assert!(!receive.is_paused() && uart.interrupt_on);
    // And what comes after interrupts again.
    uart.arrive(&[7]);
    assert_eq!(uart.interrupts, interrupts + 1);
}
