//! USB's device side, as Zephyr's `usb/device_next` and `udc` have it: a device's descriptors, chapter 9's
//! standard requests, its control pipe's stages, endpoints that halt, and classes on top. Nothing here
//! touches hardware.
//!
//! The [`Device`] is driven packet by packet, as a device controller sees the bus: a SETUP, then IN and OUT
//! tokens on an endpoint, each answered with data, an ACK, a NAK or a STALL. A controller that's given
//! whole transfers, as [`usbredir`]'s is, splits them into packets first, so there's one engine for both.
//! Each [`Class`] sees only its own interfaces, endpoints by their index in its own list, and the
//! requests addressed to those.
//!
//! [`host`] is the other end, `uhc_virtual`'s logic: [`crate::usb::Pipes`] over a device in the same
//! program, so that the host side's class drivers in [`crate::usb`] are tested against these classes.

pub mod cdc_acm;
pub mod cdc_ecm;
pub mod cdc_ncm;
pub mod desc;
pub mod device;
pub mod dfu;
pub mod hid;
pub mod host;
pub mod loopback;
pub mod msc;
pub mod usbredir;

pub use crate::usb::desc::TransferKind;
pub use crate::usb::{Setup, Speed};
pub use desc::Writer;
pub use device::{Device, Identity};

/// The most endpoints a device has in each direction, EP0 among them.
pub const ENDPOINTS: usize = 16;
/// The most interfaces a configuration has.
pub const MAX_INTERFACES: usize = 8;
/// The most classes on one device.
pub const MAX_CLASSES: usize = 4;
/// The most endpoints one class has.
pub const MAX_CLASS_ENDPOINTS: usize = 4;

/// What an endpoint said to an IN token.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum In {
    /// A packet of this many bytes, put in the buffer; fewer than the endpoint's packet size ends a transfer.
    Packet(usize),
    /// Nothing to send yet.
    Nak,
    /// Halted, or a request refused.
    Stall,
}

/// What an endpoint said to an OUT packet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Out {
    /// Taken.
    Ack,
    /// No room yet: send it again later.
    Nak,
    /// Halted, or a request refused.
    Stall,
}

/// A request that isn't done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stall;

/// An endpoint a class wants, before the device gives it an address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EndpointSpec {
    pub kind: TransferKind,
    pub is_in: bool,
    /// For interrupt endpoints; a bulk endpoint's is the most its speed allows, 64 or 512.
    pub max_packet: u16,
    /// How often an interrupt endpoint is polled, in milliseconds.
    pub interval_ms: u8,
}

impl EndpointSpec {
    pub const fn bulk(is_in: bool) -> Self {
        Self {
            kind: TransferKind::Bulk,
            is_in,
            max_packet: 0,
            interval_ms: 0,
        }
    }

    pub const fn interrupt(is_in: bool, max_packet: u16, interval_ms: u8) -> Self {
        Self {
            kind: TransferKind::Interrupt,
            is_in,
            max_packet,
            interval_ms,
        }
    }

    /// Its wMaxPacketSize at a speed.
    pub const fn packet_size(&self, speed: Speed) -> u16 {
        match (self.kind, speed) {
            (TransferKind::Bulk, Speed::High) => 512,
            (TransferKind::Bulk, Speed::Super) => 1024,
            (TransferKind::Bulk, _) => 64,
            _ => self.max_packet,
        }
    }

    /// Its bInterval at a speed: frames at low and full speed, an exponent of microframes at high.
    pub const fn interval(&self, speed: Speed) -> u8 {
        match self.kind {
            TransferKind::Interrupt | TransferKind::Isochronous => match speed {
                Speed::Low | Speed::Full => self.interval_ms,
                _ => {
                    // The largest power of two of microframes that's no longer than asked, as 1 + its exponent.
                    let microframes = self.interval_ms as u32 * 8;
                    if microframes == 0 {
                        return 1;
                    }
                    let exponent = 31 - microframes.leading_zeros();
                    let exponent = if exponent > 15 { 15 } else { exponent };
                    exponent as u8 + 1
                }
            },
            _ => 0,
        }
    }
}

/// A function of the device: CDC ACM, HID, mass storage and so on. Its interfaces are numbered from 0 and
/// its endpoints by their index in [`Class::endpoints`]; the device turns those into what's on the bus.
pub trait Class {
    /// How many interfaces it has.
    fn interfaces(&self) -> u8;
    /// The endpoints it wants, which the device numbers in order.
    fn endpoints(&self) -> &[EndpointSpec];
    /// Where the device put it: its first interface's number on the bus.
    fn bound(&mut self, _first_interface: u8) {}
    /// The speed the device goes at, told once as it's bound, for a class that has to know its bulk
    /// endpoints' packet size to see where a transfer from the host ends.
    fn at_speed(&mut self, _speed: Speed) {}
    /// Its descriptors, after the configuration's own.
    fn descriptors(&self, out: &mut Writer<'_>);
    /// How many alternate settings one of its interfaces has.
    fn alternates(&self, _interface: u8) -> u8 {
        1
    }
    /// A bus reset, after [`Class::configured`]`(false)` if it was configured: DFU's run-time mode ends at
    /// one.
    fn reset(&mut self) {}
    /// Its configuration was chosen, or taken away by a reset or SET_CONFIGURATION(0).
    fn configured(&mut self, _on: bool) {}
    /// SET_INTERFACE: one of its interfaces has another setting, which [`Class::alternates`] allows.
    fn set_alternate(&mut self, _interface: u8, _alternate: u8) {}
    /// A class or vendor request to one of its interfaces or endpoints, or GET_DESCRIPTOR to an interface
    /// of its: `data` is what an OUT request brought, and an IN request's answer goes in `reply`, of which
    /// as much as asked for is sent.
    fn control(&mut self, _setup: &Setup, _data: &[u8], _reply: &mut [u8]) -> Result<usize, Stall> {
        Err(Stall)
    }
    /// A request to one of its interfaces that the device refused before it got here, as its data was longer
    /// than the control pipe takes: for a class with errors of its own to keep, as DFU's.
    fn control_refused(&mut self, _setup: &Setup) {}
    /// A vendor request to the device, as Zephyr's `usbd_cctx_vendor_req` has a class register: `None` for one
    /// that isn't its own, which is then another class's or refused.
    fn vendor_request(&mut self, _setup: &Setup, _data: &[u8], _reply: &mut [u8]) -> Option<Result<usize, Stall>> {
        None
    }
    /// An IN token on an endpoint of its, with room for a packet.
    fn in_packet(&mut self, _endpoint: usize, _buffer: &mut [u8]) -> In {
        In::Nak
    }
    /// An OUT packet for an endpoint of its.
    fn out_packet(&mut self, _endpoint: usize, _data: &[u8]) -> Out {
        Out::Nak
    }
    /// The host cleared an endpoint's halt with CLEAR_FEATURE(ENDPOINT_HALT).
    fn halt_cleared(&mut self, _endpoint: usize) {}
    /// A string descriptor of its, by the index [`Writer::string`] gave out, counting from 0.
    fn string(&self, _index: u8) -> Option<&str> {
        None
    }
}

/// Bytes of a UTF-16 string descriptor for `text`, as much as fits in `out` and in a descriptor's 255.
pub fn string_descriptor(text: &str, out: &mut [u8]) -> usize {
    let room = out.len().min(254);
    let mut length = 2;
    for unit in text.encode_utf16() {
        if length + 2 > room {
            break;
        }
        out[length..length + 2].copy_from_slice(&unit.to_le_bytes());
        length += 2;
    }
    if out.len() >= 2 {
        out[0] = length as u8;
        out[1] = crate::usb::desc::STRING;
    }
    length.min(out.len())
}
