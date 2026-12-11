//! CDC's Ethernet control model, as Zephyr's `usbd_cdc_ecm`: an Ethernet link to the host, one frame a
//! bulk transfer each way. Two interfaces in an association: the communication interface, with CDC's header,
//! union and Ethernet networking descriptors and a notification endpoint, and the data interface, whose
//! setting 0 has no endpoints and setting 1 a bulk endpoint each way. The host chooses setting 1 to start the
//! link, and is told it's connected by NETWORK_CONNECTION, after CONNECTION_SPEED_CHANGE, on the notification
//! endpoint, as CDC ECM 1.2's 6.3 has it. Linux's `cdc_ether` turns its carrier on without waiting for it.
//!
//! The Ethernet networking descriptor's iMACAddress is the host's end's address, a string of twelve hex
//! digits; the device's own is another, the application's.
//!
//! A frame from the host ends at a short packet. Linux never sends a zero-length one: for a frame that's a
//! whole number of packets it sends a byte of 0 after it, which is taken off when what's in the frame says
//! it's one longer than it should be, as Zephyr does. A frame longer than [`MAX_FRAME`] is dropped whole.
//! A frame to the host that's a whole number of packets is followed by a zero-length packet.

use super::{Class, EndpointSpec, In, Out, Setup, Speed, Stall, Writer};
use crate::usb::request_type::{CLASS, IN as TO_HOST, INTERFACE};

pub const CLASS_CDC: u8 = 0x02;
pub const SUBCLASS_ECM: u8 = 0x06;
pub const CLASS_CDC_DATA: u8 = 0x0a;
pub const CS_INTERFACE: u8 = 0x24;
pub const HEADER: u8 = 0x00;
pub const UNION: u8 = 0x06;
pub const ETHERNET_NETWORKING: u8 = 0x0f;

pub const SET_ETHERNET_MULTICAST_FILTERS: u8 = 0x40;
pub const SET_ETHERNET_PACKET_FILTER: u8 = 0x43;
pub const GET_ETHERNET_STATISTIC: u8 = 0x44;

pub const NETWORK_CONNECTION: u8 = 0x00;
pub const CONNECTION_SPEED_CHANGE: u8 = 0x2a;

/// The largest frame, without its checksum: 1500 bytes of data, Ethernet's header and a VLAN tag.
pub const MAX_FRAME: usize = 1518;

pub const NOTIFY: usize = 0;
pub const DATA_IN: usize = 1;
pub const DATA_OUT: usize = 2;

/// Notifications are 8 bytes, or 16 with CONNECTION_SPEED_CHANGE's two bit rates.
pub(crate) const NOTIFY_PACKET: u16 = 16;

pub(crate) const ENDPOINTS: [EndpointSpec; 3] = [
    EndpointSpec::interrupt(true, NOTIFY_PACKET, 16),
    EndpointSpec::bulk(true),
    EndpointSpec::bulk(false),
];

/// A bulk endpoint's packet size at a speed.
pub(crate) fn bulk_packet(speed: Speed) -> usize {
    usize::from(EndpointSpec::bulk(true).packet_size(speed))
}

/// The bit rate the device says it has, each way: the bus's.
pub(crate) fn bit_rate(speed: Speed) -> u32 {
    match speed {
        Speed::Low => 1_500_000,
        Speed::Full => 12_000_000,
        Speed::High => 480_000_000,
        // More than the field holds.
        Speed::Super => u32::MAX,
    }
}

/// What the notification endpoint owes the host, oldest first.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Notifications {
    speed: bool,
    connection: Option<bool>,
}

impl Notifications {
    pub const fn new() -> Self {
        Self {
            speed: false,
            connection: None,
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The link's state is to be told: the speed first, then whether it's connected.
    pub fn link(&mut self, up: bool) {
        self.speed |= up;
        self.connection = Some(up);
    }

    /// The next one into `buffer`, for the control interface `interface`.
    pub fn next(&mut self, interface: u8, speed: Speed, buffer: &mut [u8]) -> In {
        let request_type = TO_HOST | CLASS | INTERFACE;
        let mut packet = [0u8; NOTIFY_PACKET as usize];
        let length = if self.speed {
            self.speed = false;
            let rate = bit_rate(speed).to_le_bytes();
            packet[..8].copy_from_slice(&[request_type, CONNECTION_SPEED_CHANGE, 0, 0, interface, 0, 8, 0]);
            packet[8..12].copy_from_slice(&rate);
            packet[12..16].copy_from_slice(&rate);
            16
        } else if let Some(up) = self.connection.take() {
            packet[..8].copy_from_slice(&[request_type, NETWORK_CONNECTION, u8::from(up), 0, interface, 0, 0, 0]);
            8
        } else {
            return In::Nak;
        };
        if buffer.len() < length {
            // An endpoint smaller than its own descriptor says: nothing can be sent.
            return In::Stall;
        }
        buffer[..length].copy_from_slice(&packet[..length]);
        In::Packet(length)
    }
}

/// A queue of whole frames, `N` of up to `SIZE` bytes, in place.
pub struct Frames<const N: usize, const SIZE: usize> {
    frames: [[u8; SIZE]; N],
    lengths: [usize; N],
    head: usize,
    count: usize,
}

impl<const N: usize, const SIZE: usize> Default for Frames<N, SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize, const SIZE: usize> Frames<N, SIZE> {
    pub const fn new() -> Self {
        Self {
            frames: [[0; SIZE]; N],
            lengths: [0; N],
            head: 0,
            count: 0,
        }
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.count = 0;
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn is_full(&self) -> bool {
        self.count == N
    }

    /// The slot the next frame goes in, if there's one free.
    pub fn back(&mut self) -> Option<&mut [u8; SIZE]> {
        if self.is_full() {
            return None;
        }
        Some(&mut self.frames[(self.head + self.count) % N])
    }

    /// What's in [`Frames::back`] is a frame of `length` bytes.
    pub fn commit(&mut self, length: usize) {
        if self.is_full() {
            return;
        }
        self.lengths[(self.head + self.count) % N] = length.min(SIZE);
        self.count += 1;
    }

    /// Puts a copy of `frame` at the back, if there's room and it fits.
    pub fn push(&mut self, frame: &[u8]) -> bool {
        if frame.len() > SIZE {
            return false;
        }
        let Some(slot) = self.back() else {
            return false;
        };
        slot[..frame.len()].copy_from_slice(frame);
        self.commit(frame.len());
        true
    }

    pub fn front(&self) -> Option<&[u8]> {
        if self.is_empty() {
            return None;
        }
        Some(&self.frames[self.head][..self.lengths[self.head]])
    }

    pub fn pop(&mut self) {
        if self.is_empty() {
            return;
        }
        self.head = (self.head + 1) % N;
        self.count -= 1;
    }
}

/// How long a frame says it is, by its IPv4 or IPv6 header, Ethernet's header included; `None` for one
/// that doesn't say. What Linux's byte of 0 after a frame is told apart by.
pub(crate) fn implied_length(frame: &[u8]) -> Option<usize> {
    let ethertype = u16::from_be_bytes([*frame.get(12)?, *frame.get(13)?]);
    match ethertype {
        0x0800 => Some(14 + usize::from(u16::from_be_bytes([*frame.get(16)?, *frame.get(17)?]))),
        0x86dd => Some(14 + 40 + usize::from(u16::from_be_bytes([*frame.get(18)?, *frame.get(19)?]))),
        _ => None,
    }
}

/// What a link's counted.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Counts {
    /// Frames from the host, handed on.
    pub received: u32,
    /// Frames to the host, sent.
    pub sent: u32,
    /// Frames from the host lost: too long, malformed, or with nowhere to go.
    pub dropped: u32,
    /// Linux's byte of 0 after a whole number of packets, taken off.
    pub padding_removed: u32,
}

/// CDC ECM, with `RX` frames from the host waiting to be read and `TX` waiting for the host to take.
pub struct CdcEcm<const RX: usize, const TX: usize> {
    host_mac: [u8; 12],
    packet: usize,
    speed: Speed,
    first_interface: u8,
    configured: bool,
    /// The data interface is in setting 1.
    data_on: bool,
    /// The application's side of the link is up.
    carrier: bool,
    filter: u16,
    notifications: Notifications,
    rx: Frames<RX, { MAX_FRAME + 1 }>,
    /// How much of the frame now coming is in [`Frames::back`], and whether it's already too long.
    receiving: usize,
    too_long: bool,
    /// The last packet of the frame now coming was a single byte.
    last_packet: usize,
    tx: Frames<TX, MAX_FRAME>,
    /// How much of the front frame has gone.
    sent: usize,
    owed_short: bool,
    counts: Counts,
}

impl<const RX: usize, const TX: usize> CdcEcm<RX, TX> {
    /// `host_mac` is the host's end's address, which it's told in iMACAddress.
    pub const fn new(host_mac: [u8; 6]) -> Self {
        Self {
            host_mac: mac_text(host_mac),
            packet: 64,
            speed: Speed::Full,
            first_interface: 0,
            configured: false,
            data_on: false,
            carrier: true,
            filter: 0,
            notifications: Notifications::new(),
            rx: Frames::new(),
            receiving: 0,
            too_long: false,
            last_packet: 0,
            tx: Frames::new(),
            sent: 0,
            owed_short: false,
            counts: Counts {
                received: 0,
                sent: 0,
                dropped: 0,
                padding_removed: 0,
            },
        }
    }

    /// Whether the host has started the link: configured, with the data interface in setting 1.
    pub fn is_up(&self) -> bool {
        self.configured && self.data_on
    }

    /// The application's side of the link going up or down, which the host is told.
    pub fn set_carrier(&mut self, up: bool) {
        if self.carrier != up && self.is_up() {
            self.notifications.link(up);
        }
        self.carrier = up;
    }

    /// The host's SET_ETHERNET_PACKET_FILTER.
    pub fn packet_filter(&self) -> u16 {
        self.filter
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    /// Queues a frame for the host; `false` if there's no room, or the link isn't up, or it's too long.
    pub fn send(&mut self, frame: &[u8]) -> bool {
        if !self.is_up() || !self.carrier || frame.is_empty() {
            return false;
        }
        self.tx.push(frame)
    }

    /// Whether [`CdcEcm::send`] has room.
    pub fn can_send(&self) -> bool {
        self.is_up() && !self.tx.is_full()
    }

    /// Takes the oldest frame from the host into `out`, saying how long it was; a frame longer than `out` is
    /// lost.
    pub fn receive(&mut self, out: &mut [u8]) -> Option<usize> {
        let frame = self.rx.front()?;
        let length = frame.len();
        let taken = if length <= out.len() {
            out[..length].copy_from_slice(frame);
            Some(length)
        } else {
            self.counts.dropped += 1;
            Some(0)
        };
        self.rx.pop();
        taken
    }

    pub fn has_received(&self) -> bool {
        !self.rx.is_empty()
    }

    fn reset_data(&mut self) {
        self.rx.clear();
        self.tx.clear();
        self.receiving = 0;
        self.too_long = false;
        self.last_packet = 0;
        self.sent = 0;
        self.owed_short = false;
        self.notifications.clear();
    }

    /// A frame's last packet has come.
    fn frame_done(&mut self) {
        let mut length = self.receiving;
        let too_long = self.too_long;
        self.receiving = 0;
        self.too_long = false;
        if too_long || length == 0 {
            if too_long {
                self.counts.dropped += 1;
            }
            return;
        }
        let Some(slot) = self.rx.back() else {
            self.counts.dropped += 1;
            return;
        };
        if self.last_packet == 1
            && slot[length - 1] == 0
            && (length - 1).is_multiple_of(self.packet)
            && implied_length(&slot[..length - 1]) == Some(length - 1)
        {
            length -= 1;
            self.counts.padding_removed += 1;
        }
        if length > MAX_FRAME {
            self.counts.dropped += 1;
            return;
        }
        self.rx.commit(length);
        self.counts.received += 1;
    }
}

/// An Ethernet address as iMACAddress has it: twelve hex digits, upper case.
pub(crate) const fn mac_text(mac: [u8; 6]) -> [u8; 12] {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut text = [0; 12];
    let mut index = 0;
    while index < 6 {
        text[2 * index] = HEX[(mac[index] >> 4) as usize];
        text[2 * index + 1] = HEX[(mac[index] & 0x0f) as usize];
        index += 1;
    }
    text
}

/// The Ethernet networking functional descriptor: iMACAddress, no statistics, the largest segment, no
/// multicast or power filters.
pub(crate) fn ethernet_descriptor(mac_string: u8) -> [u8; 13] {
    let [segment_low, segment_high] = 1514u16.to_le_bytes();
    [
        13,
        CS_INTERFACE,
        ETHERNET_NETWORKING,
        mac_string,
        0,
        0,
        0,
        0,
        segment_low,
        segment_high,
        0,
        0,
        0,
    ]
}

impl<const RX: usize, const TX: usize> Class for CdcEcm<RX, TX> {
    fn interfaces(&self) -> u8 {
        2
    }

    fn endpoints(&self) -> &[EndpointSpec] {
        &ENDPOINTS
    }

    fn bound(&mut self, first_interface: u8) {
        self.first_interface = first_interface;
    }

    fn at_speed(&mut self, speed: Speed) {
        self.speed = speed;
        self.packet = bulk_packet(speed);
    }

    fn descriptors(&self, out: &mut Writer<'_>) {
        let control = out.interface_number(0);
        let data = out.interface_number(1);
        out.association(0, 2, (CLASS_CDC, SUBCLASS_ECM, 0));
        out.interface(0, 0, 1, (CLASS_CDC, SUBCLASS_ECM, 0), 0);
        // Header, CDC 1.20.
        out.raw(&[5, CS_INTERFACE, HEADER, 0x20, 0x01]);
        out.raw(&[5, CS_INTERFACE, UNION, control, data]);
        out.raw(&ethernet_descriptor(out.string(0)));
        out.endpoint(NOTIFY);
        out.interface(1, 0, 0, (CLASS_CDC_DATA, 0, 0), 0);
        out.interface(1, 1, 2, (CLASS_CDC_DATA, 0, 0), 0);
        out.endpoint(DATA_IN);
        out.endpoint(DATA_OUT);
    }

    fn alternates(&self, interface: u8) -> u8 {
        if interface == 1 { 2 } else { 1 }
    }

    fn configured(&mut self, on: bool) {
        self.configured = on;
        self.data_on = false;
        self.filter = 0;
        self.reset_data();
    }

    fn set_alternate(&mut self, interface: u8, alternate: u8) {
        if interface != 1 {
            return;
        }
        // Either way, what was going is gone: setting 0 stops the link, and choosing setting 1 again starts
        // it afresh, as a host does to reset it.
        self.reset_data();
        self.data_on = alternate == 1;
        if self.data_on && self.carrier {
            self.notifications.link(true);
        }
    }

    fn control(&mut self, setup: &Setup, data: &[u8], _reply: &mut [u8]) -> Result<usize, Stall> {
        // CDC's own requests, to the communication interface only.
        if setup.request_type & 0x60 != CLASS || setup.request_type & 0x1f != INTERFACE || setup.index & 0xff != 0 {
            return Err(Stall);
        }
        match (setup.request, setup.is_in()) {
            (SET_ETHERNET_PACKET_FILTER, false) if setup.length == 0 && data.is_empty() => {
                self.filter = setup.value;
                Ok(0)
            }
            // No multicast filters, as the descriptor says, and no statistics.
            _ => Err(Stall),
        }
    }

    fn in_packet(&mut self, endpoint: usize, buffer: &mut [u8]) -> In {
        match endpoint {
            NOTIFY if self.configured => {
                let interface = self.first_interface;
                self.notifications.next(interface, self.speed, buffer)
            }
            DATA_IN if self.is_up() => {
                if self.owed_short {
                    self.owed_short = false;
                    return In::Packet(0);
                }
                let Some(frame) = self.tx.front() else {
                    return In::Nak;
                };
                let chunk = (frame.len() - self.sent).min(buffer.len());
                buffer[..chunk].copy_from_slice(&frame[self.sent..self.sent + chunk]);
                self.sent += chunk;
                if self.sent == frame.len() {
                    self.owed_short = chunk == buffer.len();
                    self.sent = 0;
                    self.tx.pop();
                    self.counts.sent += 1;
                }
                In::Packet(chunk)
            }
            _ => In::Nak,
        }
    }

    fn out_packet(&mut self, endpoint: usize, data: &[u8]) -> Out {
        if endpoint != DATA_OUT {
            return Out::Stall;
        }
        if !self.is_up() {
            return Out::Nak;
        }
        // A frame starts only where there's room for all of it.
        if self.receiving == 0 && !self.too_long && self.rx.is_full() {
            return Out::Nak;
        }
        if !self.too_long {
            match self.rx.back() {
                Some(slot) if self.receiving + data.len() <= slot.len() => {
                    slot[self.receiving..self.receiving + data.len()].copy_from_slice(data);
                    self.receiving += data.len();
                }
                _ => {
                    self.too_long = true;
                    self.receiving = 0;
                }
            }
        }
        self.last_packet = data.len();
        if data.len() < self.packet {
            self.frame_done();
        }
        Out::Ack
    }

    fn string(&self, index: u8) -> Option<&str> {
        match index {
            0 => core::str::from_utf8(&self.host_mac).ok(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
