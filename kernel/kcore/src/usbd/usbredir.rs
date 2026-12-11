//! A device controller whose bus is usbredir's protocol (usbredir's `usb-redirection-protocol.md`, version
//! 0.7), on whatever byte stream carries it: this side is what the protocol calls the usb-host, the side
//! with the device, and QEMU's `usb-redir` is the usb-guest, which plugs what it's told about into one of
//! its emulated host controllers' ports.
//!
//! The protocol is a level above the bus. It carries whole transfers, not packets, so each is split into
//! packets for the [`Device`] here, and the answer gathered back into one. It has its own packets for what
//! a host controller does to a device rather than asks of it, a reset, SET_CONFIGURATION and SET_INTERFACE,
//! and QEMU handles SET_ADDRESS itself and never sends it: a usb-host is a device that already has an
//! address. Interrupt IN endpoints are polled here, once the guest asks, and what they give is sent as it
//! comes. What the device is made of, its endpoints' kinds and sizes and its interfaces' classes, is said
//! before it's plugged in and after each change, read from its own configuration descriptor as a usb-host
//! reads a real device's.
//!
//! A transfer that can't finish yet is kept: an IN until its endpoint has data, an OUT until its endpoint
//! takes the rest, and nothing more is read from the stream until then, which holds the guest back. One IN
//! transfer at a time is being gathered; others wait their turn. Isochronous endpoints, bulk streams and
//! buffered bulk receiving are *absent*, and refused if asked for.

use super::{Class, Device, In, Out, TransferKind};
use crate::usb::desc::{CONFIGURATION, ENDPOINT, INTERFACE};

pub const HELLO: u32 = 0;
pub const DEVICE_CONNECT: u32 = 1;
pub const DEVICE_DISCONNECT: u32 = 2;
pub const RESET: u32 = 3;
pub const INTERFACE_INFO: u32 = 4;
pub const EP_INFO: u32 = 5;
pub const SET_CONFIGURATION: u32 = 6;
pub const GET_CONFIGURATION: u32 = 7;
pub const CONFIGURATION_STATUS: u32 = 8;
pub const SET_ALT_SETTING: u32 = 9;
pub const GET_ALT_SETTING: u32 = 10;
pub const ALT_SETTING_STATUS: u32 = 11;
pub const START_ISO_STREAM: u32 = 12;
pub const STOP_ISO_STREAM: u32 = 13;
pub const ISO_STREAM_STATUS: u32 = 14;
pub const START_INTERRUPT_RECEIVING: u32 = 15;
pub const STOP_INTERRUPT_RECEIVING: u32 = 16;
pub const INTERRUPT_RECEIVING_STATUS: u32 = 17;
pub const ALLOC_BULK_STREAMS: u32 = 18;
pub const FREE_BULK_STREAMS: u32 = 19;
pub const BULK_STREAMS_STATUS: u32 = 20;
pub const CANCEL_DATA_PACKET: u32 = 21;
pub const FILTER_REJECT: u32 = 22;
pub const FILTER_FILTER: u32 = 23;
pub const DEVICE_DISCONNECT_ACK: u32 = 24;
pub const START_BULK_RECEIVING: u32 = 25;
pub const STOP_BULK_RECEIVING: u32 = 26;
pub const BULK_RECEIVING_STATUS: u32 = 27;
pub const CONTROL_PACKET: u32 = 100;
pub const BULK_PACKET: u32 = 101;
pub const ISO_PACKET: u32 = 102;
pub const INTERRUPT_PACKET: u32 = 103;
pub const BUFFERED_BULK_PACKET: u32 = 104;

/// Capabilities, as bits of the hello's first word.
pub const CAP_BULK_STREAMS: u32 = 1 << 0;
pub const CAP_CONNECT_DEVICE_VERSION: u32 = 1 << 1;
pub const CAP_FILTER: u32 = 1 << 2;
pub const CAP_DEVICE_DISCONNECT_ACK: u32 = 1 << 3;
pub const CAP_EP_INFO_MAX_PACKET_SIZE: u32 = 1 << 4;
pub const CAP_64BITS_IDS: u32 = 1 << 5;
pub const CAP_32BITS_BULK_LENGTH: u32 = 1 << 6;
pub const CAP_BULK_RECEIVING: u32 = 1 << 7;

/// What this side offers: what QEMU needs before it will put a device on an xHCI controller, and the
/// device's version in its connect.
pub const CAPS: u32 =
    CAP_CONNECT_DEVICE_VERSION | CAP_EP_INFO_MAX_PACKET_SIZE | CAP_64BITS_IDS | CAP_32BITS_BULK_LENGTH;

pub const SUCCESS: u8 = 0;
pub const CANCELLED: u8 = 1;
pub const INVAL: u8 = 2;
pub const IOERROR: u8 = 3;
pub const STALL: u8 = 4;
pub const TIMEOUT: u8 = 5;
pub const BABBLE: u8 = 6;

const SPEED_LOW: u8 = 0;
const SPEED_FULL: u8 = 1;
const SPEED_HIGH: u8 = 2;
const SPEED_SUPER: u8 = 3;

/// The hello's version string.
pub const VERSION: &[u8] = b"hermes usbd usbredir 0.1";
/// How long the hello is: the version's 64 bytes and one word of capabilities.
const HELLO_LENGTH: usize = 68;
/// The longest header: a 64-bit id's.
const HEADER_MAX: usize = 16;
/// The most IN transfers waiting at once, unless told otherwise.
pub const PENDING: usize = 8;
/// The most packets an interrupt IN endpoint gives in one [`Bridge::poll`].
pub const INTERRUPT_PER_POLL: usize = 8;
/// The most interfaces and endpoints said to the guest, as the protocol's arrays are.
const SLOTS: usize = 32;

/// What [`fill_ring`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Filled {
    pub moved: usize,
    /// Bytes read that the ring had no room for: none, unless `read` gives more than it's asked for.
    pub lost: usize,
    /// The ring's full, and what's left is still the UART's: its receive interrupt is to be turned off until
    /// there's room, so that the far end is held back rather than bytes lost.
    pub full: bool,
}

/// Moves what a UART's receiver has, by `read` into the slice it's given, into `ring`, never asking for more
/// than the ring has room for.
pub fn fill_ring<const R: usize>(
    ring: &mut crate::buf::ring_buffer::RingBuffer<R>,
    mut read: impl FnMut(&mut [u8]) -> usize,
) -> Filled {
    let mut chunk = [0u8; 32];
    let mut filled = Filled::default();
    loop {
        let room = ring.space().min(chunk.len());
        if room == 0 {
            filled.full = true;
            return filled;
        }
        let count = read(&mut chunk[..room]).min(room);
        if count == 0 {
            return filled;
        }
        let put = ring.put(&chunk[..count]);
        filled.moved += put;
        filled.lost += count - put;
    }
}

/// A UART's receiver, as [`Receive`] drives it.
pub trait Receiver {
    /// Takes what's arrived, as far as `chunk` goes, saying how much.
    fn read(&mut self, chunk: &mut [u8]) -> usize;
    /// Turns its receive interrupt on or off.
    fn interrupt(&mut self, on: bool);
}

/// A UART's received bytes kept in a ring of `R`, without loss: once the ring's full, what's left stays in the
/// UART and its receive interrupt's off, which holds the far end back, until [`Receive::resume`] once there's
/// room. That then takes what waited itself, as a UART such as the AN385's CMSDK only interrupts for a byte that
/// comes after its receive interrupt's turned on, and the one waiting would never be taken.
pub struct Receive<const R: usize> {
    pub ring: crate::buf::ring_buffer::RingBuffer<R>,
    paused: bool,
}

impl<const R: usize> Default for Receive<R> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const R: usize> Receive<R> {
    pub const fn new() -> Self {
        Self {
            ring: crate::buf::ring_buffer::RingBuffer::new(),
            paused: false,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// What the receive interrupt does: takes what's there, as far as there's room, and turns the interrupt
    /// off if the ring's full.
    pub fn drain(&mut self, receiver: &mut impl Receiver) -> Filled {
        let filled = fill_ring(&mut self.ring, |chunk| receiver.read(chunk));
        if filled.full {
            receiver.interrupt(false);
            self.paused = true;
        }
        filled
    }

    /// Once something's been taken from the ring: a receiver held back is let go, and what waited taken.
    pub fn resume(&mut self, receiver: &mut impl Receiver) -> Filled {
        if !self.paused || self.ring.space() == 0 {
            return Filled::default();
        }
        self.paused = false;
        receiver.interrupt(true);
        self.drain(receiver)
    }
}

/// Where the bytes for the guest go.
pub trait Sink {
    fn send(&mut self, bytes: &[u8]);
}

/// A transfer the guest is waiting for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Pending {
    id: u64,
    kind: u32,
    endpoint: u8,
    length: u32,
    /// The order they came in, so that an endpoint's are answered oldest first.
    order: u32,
}

/// Counts of what's been done, for a test to look at.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Counts {
    pub packets: u32,
    pub resets: u32,
    pub control: u32,
    pub bulk_in: u32,
    pub bulk_out: u32,
    pub interrupt_in: u32,
    pub cancelled: u32,
    pub refused: u32,
    pub rejected: u32,
    /// INs answered with nothing to make room for another to the same endpoint.
    pub emptied: u32,
}

/// The usb-host's half of the protocol, for one device, with `N` bytes for the largest packet either way and
/// `P` IN transfers waiting at once. A guest that has more waiting than that is held back: the next isn't read
/// until one's answered, as an endpoint's have to be answered in the order they came, and QEMU won't have
/// one answered out of turn, not even refused. Linux's `usbnet` keeps 60 waiting on a network device's bulk
/// IN endpoint.
pub struct Bridge<const N: usize, const P: usize = PENDING> {
    input: [u8; N],
    /// How much of the packet being read is in `input`.
    have: usize,
    /// Bytes of a packet too long for `input`, still to be passed over.
    skip: usize,
    /// How much of a bulk or interrupt OUT's data the device has taken, while it's taking it.
    delivering: Option<usize>,
    /// An IN transfer in `input` with no room in `pending` yet, holding the guest back until there is.
    held_in: bool,
    peer_caps: Option<u32>,
    connected: bool,
    pending: [Option<Pending>; P],
    next_order: u32,
    /// The IN transfer being gathered, by its place in `pending`, and how much is in `gathered`.
    gathering: Option<usize>,
    gathered: [u8; N],
    gathered_length: usize,
    /// Interrupt IN endpoints the guest has asked to be polled, by number.
    receiving: u16,
    interrupt_id: u64,
    counts: Counts,
}

impl<const N: usize, const P: usize> Default for Bridge<N, P> {
    fn default() -> Self {
        Self::new()
    }
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

impl<const N: usize, const P: usize> Bridge<N, P> {
    pub const fn new() -> Self {
        Self {
            input: [0; N],
            have: 0,
            skip: 0,
            delivering: None,
            held_in: false,
            peer_caps: None,
            connected: false,
            pending: [None; P],
            next_order: 0,
            gathering: None,
            gathered: [0; N],
            gathered_length: 0,
            receiving: 0,
            interrupt_id: 0,
            counts: Counts {
                packets: 0,
                resets: 0,
                control: 0,
                bulk_in: 0,
                bulk_out: 0,
                interrupt_in: 0,
                cancelled: 0,
                refused: 0,
                rejected: 0,
                emptied: 0,
            },
        }
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    /// Whether an OUT transfer the device had no room for is holding the guest back.
    pub fn is_holding(&self) -> bool {
        self.delivering.is_some() || self.held_in
    }

    /// Whether the guest has any IN transfer waiting.
    pub fn ins_waiting(&self) -> bool {
        self.pending.iter().any(Option::is_some)
    }

    /// Whether the guest has been told about the device.
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// The guest's capabilities, once its hello has come.
    pub fn peer_caps(&self) -> Option<u32> {
        self.peer_caps
    }

    fn both(&self, cap: u32) -> bool {
        CAPS & cap != 0 && self.peer_caps.is_some_and(|caps| caps & cap != 0)
    }

    fn header_length(&self) -> usize {
        if self.both(CAP_64BITS_IDS) { 16 } else { 12 }
    }

    fn bulk_header_length(&self) -> usize {
        if self.both(CAP_32BITS_BULK_LENGTH) { 10 } else { 8 }
    }

    /// Sends a packet: the header, then `parts` one after another.
    fn send(&self, sink: &mut dyn Sink, kind: u32, id: u64, parts: &[&[u8]]) {
        let length: usize = parts.iter().map(|part| part.len()).sum();
        let mut header = [0u8; HEADER_MAX];
        header[..4].copy_from_slice(&kind.to_le_bytes());
        header[4..8].copy_from_slice(&(length as u32).to_le_bytes());
        header[8..16].copy_from_slice(&id.to_le_bytes());
        sink.send(&header[..self.header_length()]);
        for part in parts {
            sink.send(part);
        }
    }

    /// The first thing either side says, with 32-bit ids whatever's offered, as nothing's known of the
    /// other side yet.
    pub fn start(&mut self, sink: &mut dyn Sink) {
        let mut hello = [0u8; HELLO_LENGTH];
        hello[..VERSION.len()].copy_from_slice(VERSION);
        hello[64..].copy_from_slice(&CAPS.to_le_bytes());
        let mut header = [0u8; 12];
        header[..4].copy_from_slice(&HELLO.to_le_bytes());
        header[4..8].copy_from_slice(&(HELLO_LENGTH as u32).to_le_bytes());
        sink.send(&header);
        sink.send(&hello);
    }

    /// Bytes from the guest, as many as can be dealt with now: what's returned is how many were, and the
    /// rest have to be given again once [`Bridge::poll`] has let a waiting OUT transfer finish.
    pub fn receive(
        &mut self,
        device: &mut Device,
        classes: &mut [&mut dyn Class],
        bytes: &[u8],
        sink: &mut dyn Sink,
    ) -> usize {
        let mut used = 0;
        while self.delivering.is_none() && !self.held_in {
            if self.skip > 0 {
                let passed = self.skip.min(bytes.len() - used);
                self.skip -= passed;
                used += passed;
                if self.skip > 0 {
                    break;
                }
                continue;
            }
            // Until the guest's hello has come, its header's id is 32 bits, as is ours.
            let header = self.header_length();
            let total = if self.have < header {
                header
            } else {
                header + le32(&self.input, 4) as usize
            };
            // A packet longer than anything kept: its own header is read, then it's refused and passed over.
            let target = if total > N {
                header + (total - header).min(10)
            } else {
                total
            };
            let take = (target - self.have).min(bytes.len() - used);
            self.input[self.have..self.have + take].copy_from_slice(&bytes[used..used + take]);
            self.have += take;
            used += take;
            if self.have < target {
                break;
            }
            if total == header && le32(&self.input, 4) != 0 {
                // The header's just come, and says there's more.
                continue;
            }
            if total > N {
                self.counts.refused += 1;
                let mut head = [0u8; 10];
                head[..target - header].copy_from_slice(&self.input[header..target]);
                self.refuse(sink, le32(&self.input, 0), self.id(), &head);
                self.skip = total - target;
                self.have = 0;
                continue;
            }
            self.dispatch(device, classes, sink);
            if self.delivering.is_none() && !self.held_in {
                self.have = 0;
            }
        }
        used
    }

    /// The id in the header of the packet in `input`.
    fn id(&self) -> u64 {
        if self.header_length() == 16 {
            let mut id = [0u8; 8];
            id.copy_from_slice(&self.input[8..16]);
            u64::from_le_bytes(id)
        } else {
            u64::from(le32(&self.input, 8))
        }
    }

    /// Answers a transfer that can't be done, with nothing moved; `head` is its own header.
    fn refuse(&self, sink: &mut dyn Sink, kind: u32, id: u64, head: &[u8; 10]) {
        match kind {
            CONTROL_PACKET => {
                let mut reply = *head;
                reply[3] = INVAL;
                reply[8..10].copy_from_slice(&[0, 0]);
                self.send(sink, kind, id, &[&reply]);
            }
            BULK_PACKET => {
                let mut reply = *head;
                reply[1] = INVAL;
                reply[2..4].copy_from_slice(&[0, 0]);
                reply[8..10].copy_from_slice(&[0, 0]);
                let length = self.bulk_header_length();
                self.send(sink, kind, id, &[&reply[..length]]);
            }
            _ => {
                let mut reply = *head;
                reply[1] = INVAL;
                reply[2..4].copy_from_slice(&[0, 0]);
                self.send(sink, kind, id, &[&reply[..4]]);
            }
        }
    }

    fn dispatch(&mut self, device: &mut Device, classes: &mut [&mut dyn Class], sink: &mut dyn Sink) {
        self.counts.packets += 1;
        let header = self.header_length();
        let kind = le32(&self.input, 0);
        let length = le32(&self.input, 4) as usize;
        let id = self.id();
        let mut body = [0u8; 16];
        let small = length.min(body.len());
        body[..small].copy_from_slice(&self.input[header..header + small]);
        match kind {
            HELLO => {
                // The capabilities' first word, after the 64 bytes of the version.
                let caps = if length >= HELLO_LENGTH {
                    le32(&self.input, header + 64)
                } else {
                    0
                };
                self.peer_caps = Some(caps);
                if !self.connected {
                    self.connect(device, classes, sink);
                }
            }
            RESET => {
                self.counts.resets += 1;
                self.reset(device, classes);
                self.receiving = 0;
            }
            SET_CONFIGURATION if length >= 1 => {
                let value = body[0];
                let ok = self.standard(device, classes, [0x00, 9, value, 0, 0, 0, 0, 0]);
                self.describe(device, classes, sink);
                let status = if ok { SUCCESS } else { STALL };
                self.send(sink, CONFIGURATION_STATUS, id, &[&[status, device.configuration()]]);
            }
            GET_CONFIGURATION => {
                self.send(sink, CONFIGURATION_STATUS, id, &[&[SUCCESS, device.configuration()]]);
            }
            SET_ALT_SETTING if length >= 2 => {
                let (interface, alternate) = (body[0], body[1]);
                let ok = self.standard(device, classes, [0x01, 11, alternate, 0, interface, 0, 0, 0]);
                self.describe(device, classes, sink);
                let status = if ok { SUCCESS } else { STALL };
                self.send(
                    sink,
                    ALT_SETTING_STATUS,
                    id,
                    &[&[status, interface, device.alternate(interface)]],
                );
            }
            GET_ALT_SETTING if length >= 1 => {
                let interface = body[0];
                let status = if device.is_configured() { SUCCESS } else { INVAL };
                self.send(
                    sink,
                    ALT_SETTING_STATUS,
                    id,
                    &[&[status, interface, device.alternate(interface)]],
                );
            }
            START_INTERRUPT_RECEIVING | STOP_INTERRUPT_RECEIVING if length >= 1 => {
                let endpoint = body[0];
                let interrupt_in =
                    endpoint & 0x80 != 0 && device.endpoint_kind(classes, endpoint) == Some(TransferKind::Interrupt);
                let status = if interrupt_in { SUCCESS } else { INVAL };
                if interrupt_in {
                    let bit = 1 << (endpoint & 0x0f);
                    if kind == START_INTERRUPT_RECEIVING {
                        self.receiving |= bit;
                    } else {
                        self.receiving &= !bit;
                    }
                }
                self.send(sink, INTERRUPT_RECEIVING_STATUS, id, &[&[status, endpoint]]);
            }
            START_ISO_STREAM | STOP_ISO_STREAM if length >= 1 => {
                self.counts.refused += 1;
                self.send(sink, ISO_STREAM_STATUS, id, &[&[INVAL, body[0]]]);
            }
            ALLOC_BULK_STREAMS | FREE_BULK_STREAMS if length >= 4 => {
                self.counts.refused += 1;
                let mut status = [0u8; 9];
                status[..4].copy_from_slice(&body[..4]);
                status[8] = INVAL;
                self.send(sink, BULK_STREAMS_STATUS, id, &[&status]);
            }
            START_BULK_RECEIVING | STOP_BULK_RECEIVING => {
                self.counts.refused += 1;
                let endpoint = if kind == START_BULK_RECEIVING { body[8] } else { body[4] };
                let mut status = [0u8; 6];
                status[..4].copy_from_slice(&body[..4]);
                status[4] = endpoint;
                status[5] = INVAL;
                self.send(sink, BULK_RECEIVING_STATUS, id, &[&status]);
            }
            CANCEL_DATA_PACKET => self.cancel(id, sink),
            FILTER_REJECT => self.counts.rejected += 1,
            FILTER_FILTER | DEVICE_DISCONNECT_ACK => {}
            CONTROL_PACKET if length >= 10 => self.control(device, classes, sink, id, length),
            BULK_PACKET | INTERRUPT_PACKET => self.transfer(device, classes, sink, kind, id, length),
            _ => self.counts.refused += 1,
        }
    }

    /// A bus reset, after which the device is given an address at once: the guest's host controller gives
    /// it one by SET_ADDRESS, which QEMU keeps to itself, as a usb-host's device has its own already.
    fn reset(&mut self, device: &mut Device, classes: &mut [&mut dyn Class]) {
        device.reset(classes);
        self.standard(device, classes, [0x00, super::device::SET_ADDRESS, 1, 0, 0, 0, 0, 0]);
    }

    /// A standard request made by the protocol's own packets, through the device's control pipe.
    fn standard(&mut self, device: &mut Device, classes: &mut [&mut dyn Class], setup: [u8; 8]) -> bool {
        device.setup(classes, setup);
        let mut status = [0u8; 64];
        device.control_in(&mut status) == In::Packet(0)
    }

    /// Tells the guest what the device is made of, and then that it's there.
    fn connect(&mut self, device: &mut Device, classes: &mut [&mut dyn Class], sink: &mut dyn Sink) {
        self.connected = true;
        self.reset(device, classes);
        self.describe(device, classes, sink);
        let identity = *device.identity();
        let speed = match device.speed() {
            crate::usb::Speed::Low => SPEED_LOW,
            crate::usb::Speed::Full => SPEED_FULL,
            crate::usb::Speed::High => SPEED_HIGH,
            crate::usb::Speed::Super => SPEED_SUPER,
        };
        // The device's own descriptor, through its own control pipe, for its class.
        let mut descriptor = [0u8; 18];
        device.setup(classes, crate::usb::Setup::get_descriptor(1, 0, 0, 18).to_bytes());
        let mut at = 0;
        while at < descriptor.len() {
            match device.control_in(&mut descriptor[at..]) {
                In::Packet(0) | In::Nak | In::Stall => break,
                In::Packet(length) => at += length,
            }
        }
        device.control_out(classes, &[]);
        let mut connect = [0u8; 10];
        connect[0] = speed;
        connect[1..4].copy_from_slice(&descriptor[4..7]);
        connect[4..6].copy_from_slice(&identity.vendor.to_le_bytes());
        connect[6..8].copy_from_slice(&identity.product.to_le_bytes());
        connect[8..10].copy_from_slice(&identity.release.to_le_bytes());
        let length = if self.both(CAP_CONNECT_DEVICE_VERSION) { 10 } else { 8 };
        self.send(sink, DEVICE_CONNECT, 0, &[&connect[..length]]);
    }

    /// The device's endpoints and then its interfaces, as its configuration descriptor has them in their
    /// present settings, for the guest to know before it uses them.
    fn describe(&mut self, device: &mut Device, classes: &mut [&mut dyn Class], sink: &mut dyn Sink) {
        let mut configuration = [0u8; super::device::CONTROL_BUFFER];
        let length = device
            .write_configuration(classes, device.speed(), CONFIGURATION, &mut configuration)
            .unwrap_or(0);
        let mut kinds = [255u8; SLOTS];
        let mut intervals = [0u8; SLOTS];
        let mut owners = [0u8; SLOTS];
        let mut sizes = [0u16; SLOTS];
        // EP0, both ways.
        for slot in [0, 16] {
            kinds[slot] = 0;
            sizes[slot] = super::device::MAX_PACKET0;
        }
        let mut interface_count = 0usize;
        let mut numbers = [0u8; SLOTS];
        let mut classes_of = [[0u8; 3]; SLOTS];
        let mut current: Option<u8> = None;
        let mut at = if length >= 9 { 9 } else { length };
        while at + 2 <= length {
            let size = usize::from(configuration[at]);
            if size < 2 || at + size > length {
                break;
            }
            let descriptor = &configuration[at..at + size];
            match descriptor[1] {
                INTERFACE if size >= 9 => {
                    let (number, alternate) = (descriptor[2], descriptor[3]);
                    // Only the setting each interface is in now; before a configuration, setting 0.
                    if alternate == device.alternate(number) {
                        current = Some(number);
                        if interface_count < SLOTS {
                            numbers[interface_count] = number;
                            classes_of[interface_count] = [descriptor[5], descriptor[6], descriptor[7]];
                            interface_count += 1;
                        }
                    } else {
                        current = None;
                    }
                }
                ENDPOINT if size >= 7 => {
                    if let Some(interface) = current {
                        let address = descriptor[2];
                        let slot = usize::from(address & 0x0f) + if address & 0x80 != 0 { 16 } else { 0 };
                        kinds[slot] = descriptor[3] & 3;
                        intervals[slot] = descriptor[6];
                        owners[slot] = interface;
                        sizes[slot] = le16(descriptor, 4);
                    }
                }
                _ => {}
            }
            at += size;
        }
        let mut sizes_bytes = [0u8; 2 * SLOTS];
        for (slot, size) in sizes.iter().enumerate() {
            sizes_bytes[2 * slot..2 * slot + 2].copy_from_slice(&size.to_le_bytes());
        }
        let sizes_part: &[u8] = if self.both(CAP_EP_INFO_MAX_PACKET_SIZE) {
            &sizes_bytes
        } else {
            &[]
        };
        self.send(sink, EP_INFO, 0, &[&kinds, &intervals, &owners, sizes_part]);
        let mut subclasses = [0u8; SLOTS];
        let mut protocols = [0u8; SLOTS];
        let mut class_codes = [0u8; SLOTS];
        for (at, class) in classes_of.iter().enumerate().take(interface_count) {
            class_codes[at] = class[0];
            subclasses[at] = class[1];
            protocols[at] = class[2];
        }
        self.send(
            sink,
            INTERFACE_INFO,
            0,
            &[
                &(interface_count as u32).to_le_bytes(),
                &numbers,
                &class_codes,
                &subclasses,
                &protocols,
            ],
        );
    }

    /// A control transfer, all its stages through the device's control pipe at once.
    fn control(
        &mut self,
        device: &mut Device,
        classes: &mut [&mut dyn Class],
        sink: &mut dyn Sink,
        id: u64,
        length: usize,
    ) {
        self.counts.control += 1;
        let header = self.header_length();
        let mut head = [0u8; 10];
        head.copy_from_slice(&self.input[header..header + 10]);
        let (request, request_type) = (head[1], head[2]);
        let (value, index, wanted) = (le16(&head, 4), le16(&head, 6), le16(&head, 8));
        let setup = crate::usb::Setup::new(request_type, request, value, index, wanted);
        device.setup(classes, setup.to_bytes());
        let mut answer = [0u8; super::device::CONTROL_BUFFER];
        let mut moved = 0usize;
        let mut status = SUCCESS;
        if setup.is_in() {
            let wanted = usize::from(wanted).min(answer.len());
            while moved < wanted {
                let mut packet = [0u8; super::device::MAX_PACKET0 as usize];
                match device.control_in(&mut packet) {
                    In::Packet(got) => {
                        answer[moved..moved + got].copy_from_slice(&packet[..got]);
                        moved += got;
                        if got < packet.len() {
                            break;
                        }
                    }
                    In::Nak | In::Stall => {
                        status = STALL;
                        break;
                    }
                }
            }
            if status == SUCCESS && device.control_out(classes, &[]) != Out::Ack {
                status = STALL;
            }
        } else {
            let data = &self.input[header + 10..header + length];
            let data = &data[..data.len().min(usize::from(wanted))];
            for chunk in data.chunks(usize::from(super::device::MAX_PACKET0)) {
                if device.control_out(classes, chunk) != Out::Ack {
                    status = STALL;
                    break;
                }
            }
            if status == SUCCESS {
                let mut packet = [0u8; super::device::MAX_PACKET0 as usize];
                if device.control_in(&mut packet) != In::Packet(0) {
                    status = STALL;
                }
            }
            moved = if status == SUCCESS { data.len() } else { 0 };
        }
        head[3] = status;
        head[8..10].copy_from_slice(&(moved as u16).to_le_bytes());
        let data: &[u8] = if setup.is_in() { &answer[..moved] } else { &[] };
        self.send(sink, CONTROL_PACKET, id, &[&head, data]);
    }

    /// A bulk or interrupt transfer: an OUT's data is given to the device now, an IN is kept until it can
    /// be answered.
    fn transfer(
        &mut self,
        device: &mut Device,
        classes: &mut [&mut dyn Class],
        sink: &mut dyn Sink,
        kind: u32,
        id: u64,
        length: usize,
    ) {
        let header = self.header_length();
        let head_length = if kind == BULK_PACKET {
            self.bulk_header_length()
        } else {
            4
        };
        if length < head_length {
            self.counts.refused += 1;
            return;
        }
        let head = &self.input[header..header + head_length];
        let endpoint = head[0];
        let mut size = u32::from(le16(head, 2));
        if kind == BULK_PACKET && head_length == 10 {
            size |= u32::from(le16(head, 8)) << 16;
        }
        let expected = if kind == BULK_PACKET {
            TransferKind::Bulk
        } else {
            TransferKind::Interrupt
        };
        let mut copy = [0u8; 10];
        copy[..head_length].copy_from_slice(head);
        if device.endpoint_kind(classes, endpoint) != Some(expected) {
            self.counts.refused += 1;
            self.refuse(sink, kind, id, &copy);
            return;
        }
        if endpoint & 0x80 != 0 {
            if self.pending.iter().all(Option::is_some) && !self.make_room(sink, kind, id, endpoint, &copy) {
                // Kept until one's answered: nothing more is read until then.
                self.held_in = true;
                return;
            }
            // With no slot free, make_room refused it, and has answered it.
            if let Some(free) = self.pending.iter().position(Option::is_none) {
                self.pending[free] = Some(Pending {
                    id,
                    kind,
                    endpoint,
                    length: size,
                    order: self.next_order,
                });
                self.next_order = self.next_order.wrapping_add(1);
                self.gather(device, classes, sink);
            }
        } else {
            self.counts.bulk_out += 1;
            self.delivering = Some(0);
            self.deliver(device, classes, sink);
        }
    }

    /// An IN with every slot taken. Stopping the guest until one's answered would stop what's behind it too,
    /// an OUT that the waiting INs' answers may need: Linux's cdc_acm keeps 16 reads waiting and then writes.
    /// So, says whether there's room now, or the IN's been refused:
    /// - an IN to an endpoint with none waiting is refused, as it's the first of its endpoint's, and QEMU
    ///   takes an answer to the first of an endpoint's in any order;
    /// - otherwise the endpoint's oldest, with nothing gathered for it yet, is answered now with nothing, as
    ///   though the device had sent a zero-length packet, which keeps the endpoint's order;
    /// - and if that oldest is part way gathered, nothing can be done but hold the guest (`false`, nothing
    ///   answered) until it's finished, which the device's own data does.
    fn make_room(&mut self, sink: &mut dyn Sink, kind: u32, id: u64, endpoint: u8, head: &[u8; 10]) -> bool {
        let oldest = (0..P)
            .filter(|&index| self.pending[index].is_some_and(|pending| pending.endpoint == endpoint))
            .min_by_key(|&index| self.pending[index].map_or(u32::MAX, |pending| pending.order));
        let Some(oldest) = oldest else {
            self.counts.refused += 1;
            self.refuse(sink, kind, id, head);
            return true;
        };
        if self.gathering == Some(oldest) {
            return false;
        }
        let Some(pending) = self.pending[oldest].take() else {
            return false;
        };
        let had = self.gathered_length;
        self.gathered_length = 0;
        self.counts.emptied += 1;
        self.answer(sink, pending, SUCCESS);
        self.gathered_length = had;
        true
    }

    /// Gives the device more of the OUT transfer in `input`, packet by packet, answering it once all's taken.
    fn deliver(&mut self, device: &mut Device, classes: &mut [&mut dyn Class], sink: &mut dyn Sink) {
        let Some(mut at) = self.delivering else {
            return;
        };
        let header = self.header_length();
        let kind = le32(&self.input, 0);
        let length = le32(&self.input, 4) as usize;
        let head_length = if kind == BULK_PACKET {
            self.bulk_header_length()
        } else {
            4
        };
        let endpoint = self.input[header];
        let data_start = header + head_length;
        let data_length = length - head_length;
        let packet = usize::from(device.packet_size(classes, endpoint).unwrap_or(64));
        let mut status = SUCCESS;
        loop {
            let part = (data_length - at).min(packet);
            let chunk = &self.input[data_start + at..data_start + at + part];
            match device.out_packet(classes, endpoint, chunk, None) {
                Out::Ack => at += part,
                Out::Nak => {
                    // Kept until the device has room: nothing more is read until then.
                    self.delivering = Some(at);
                    return;
                }
                Out::Stall => {
                    status = STALL;
                    break;
                }
            }
            // A transfer of whole packets ends with its last; an empty one is one empty packet.
            if at == data_length {
                break;
            }
        }
        self.delivering = None;
        self.have = 0;
        let id = self.id();
        let mut head = [0u8; 10];
        head[..head_length].copy_from_slice(&self.input[header..header + head_length]);
        head[1] = status;
        let moved = at as u32;
        head[2..4].copy_from_slice(&(moved as u16).to_le_bytes());
        if head_length == 10 {
            head[8..10].copy_from_slice(&((moved >> 16) as u16).to_le_bytes());
        }
        self.send(sink, kind, id, &[&head[..head_length]]);
    }

    /// The waiting IN transfers, each endpoint's oldest first, gathered for as long as their endpoints give
    /// packets. One that's started and not finished has the gathering to itself until it is.
    fn gather(&mut self, device: &mut Device, classes: &mut [&mut dyn Class], sink: &mut dyn Sink) {
        loop {
            let mut progressed = false;
            let mut order = [usize::MAX; P];
            let mut count = 0;
            match self.gathering {
                Some(index) => {
                    order[0] = index;
                    count = 1;
                }
                None => {
                    // Each endpoint's oldest, oldest first.
                    for (index, pending) in self.pending.iter().enumerate() {
                        let Some(pending) = pending else { continue };
                        let older = |other: &Pending| other.endpoint == pending.endpoint && other.order < pending.order;
                        if !self.pending.iter().flatten().any(older) {
                            order[count] = index;
                            count += 1;
                        }
                    }
                    order[..count].sort_unstable_by_key(|&index| self.pending[index].map_or(u32::MAX, |p| p.order));
                }
            }
            for &index in &order[..count] {
                let Some(pending) = self.pending[index] else { continue };
                match self.fill(device, classes, pending) {
                    Some(status) => {
                        self.pending[index] = None;
                        self.gathering = None;
                        self.counts.bulk_in += 1;
                        self.answer(sink, pending, status);
                        self.gathered_length = 0;
                        progressed = true;
                        break;
                    }
                    None if self.gathered_length > 0 => {
                        self.gathering = Some(index);
                        return;
                    }
                    None => {}
                }
            }
            if !progressed {
                return;
            }
        }
    }

    /// More of a waiting IN transfer from its endpoint: its status once it's finished, by a short packet,
    /// all it asked for, or a STALL, or `None` while the endpoint NAKs.
    fn fill(&mut self, device: &mut Device, classes: &mut [&mut dyn Class], pending: Pending) -> Option<u8> {
        let packet = usize::from(device.packet_size(classes, pending.endpoint).unwrap_or(64)).min(1024);
        let length = (pending.length as usize).min(N);
        if length == 0 {
            return Some(SUCCESS);
        }
        loop {
            let room = (length - self.gathered_length).min(packet);
            let mut buffer = [0u8; 1024];
            match device.in_packet(classes, pending.endpoint, &mut buffer[..packet]) {
                In::Packet(got) => {
                    if got > room {
                        // More than the transfer has room for.
                        self.gathered[self.gathered_length..self.gathered_length + room]
                            .copy_from_slice(&buffer[..room]);
                        self.gathered_length += room;
                        return Some(BABBLE);
                    }
                    self.gathered[self.gathered_length..self.gathered_length + got].copy_from_slice(&buffer[..got]);
                    self.gathered_length += got;
                    if got < packet || self.gathered_length == length {
                        return Some(SUCCESS);
                    }
                }
                In::Nak => return None,
                In::Stall => return Some(STALL),
            }
        }
    }

    fn answer(&self, sink: &mut dyn Sink, pending: Pending, status: u8) {
        let moved = self.gathered_length as u32;
        let data = &self.gathered[..self.gathered_length];
        if pending.kind == BULK_PACKET {
            let mut head = [0u8; 10];
            head[0] = pending.endpoint;
            head[1] = status;
            head[2..4].copy_from_slice(&(moved as u16).to_le_bytes());
            head[8..10].copy_from_slice(&((moved >> 16) as u16).to_le_bytes());
            let length = self.bulk_header_length();
            self.send(sink, BULK_PACKET, pending.id, &[&head[..length], data]);
        } else {
            let mut head = [pending.endpoint, status, 0, 0];
            head[2..4].copy_from_slice(&(moved as u16).to_le_bytes());
            self.send(sink, INTERRUPT_PACKET, pending.id, &[&head, data]);
        }
    }

    /// The guest takes back a transfer it's waiting for, which is answered as cancelled unless it's
    /// already been answered.
    fn cancel(&mut self, id: u64, sink: &mut dyn Sink) {
        // An OUT the device has no room for can't be taken back: nothing after it is read until it's taken.
        for index in 0..P {
            if let Some(pending) = self.pending[index]
                && pending.id == id
            {
                self.pending[index] = None;
                let had = self.gathered_length;
                if self.gathering == Some(index) {
                    self.gathering = None;
                } else {
                    self.gathered_length = 0;
                }
                self.counts.cancelled += 1;
                self.answer(sink, pending, CANCELLED);
                self.gathered_length = if self.gathering.is_some() { had } else { 0 };
            }
        }
    }

    /// Goes on with whatever's waiting for the device: an OUT transfer it had no room for, IN transfers it
    /// had nothing for, and the interrupt endpoints being polled. Called whenever a class may have more to
    /// say or room to take more.
    pub fn poll(&mut self, device: &mut Device, classes: &mut [&mut dyn Class], sink: &mut dyn Sink) {
        if self.delivering.is_some() {
            self.deliver(device, classes, sink);
        }
        self.gather(device, classes, sink);
        if self.held_in && self.pending.iter().any(Option::is_none) {
            self.held_in = false;
            let (kind, length, id) = (le32(&self.input, 0), le32(&self.input, 4) as usize, self.id());
            self.transfer(device, classes, sink, kind, id, length);
            if !self.held_in {
                self.have = 0;
            }
        }
        for number in 1..16u8 {
            if self.receiving & 1 << number == 0 {
                continue;
            }
            let endpoint = 0x80 | number;
            let size = usize::from(device.packet_size(classes, endpoint).unwrap_or(0)).min(1024);
            let mut buffer = [0u8; 1024];
            // A host polls an interrupt endpoint once an interval; one that always has something, as a
            // loopback's does, would otherwise keep this here for ever.
            for _ in 0..INTERRUPT_PER_POLL {
                match device.in_packet(classes, endpoint, &mut buffer[..size]) {
                    In::Packet(got) => {
                        self.counts.interrupt_in += 1;
                        let mut head = [endpoint, SUCCESS, 0, 0];
                        head[2..4].copy_from_slice(&(got as u16).to_le_bytes());
                        let id = self.interrupt_id;
                        self.interrupt_id = self.interrupt_id.wrapping_add(1);
                        self.send(sink, INTERRUPT_PACKET, id, &[&head, &buffer[..got]]);
                    }
                    In::Nak => break,
                    In::Stall => {
                        // Receiving stops, and the guest's told why.
                        self.receiving &= !(1 << number);
                        self.send(sink, INTERRUPT_RECEIVING_STATUS, 0, &[&[STALL, endpoint]]);
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
