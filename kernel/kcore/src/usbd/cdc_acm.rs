//! CDC's abstract control model, as Zephyr's `usbd_cdc_acm`: a serial port. Two interfaces, bound by an
//! interface association: the communication interface, with the line's requests and a notification
//! endpoint, and the data interface, a bulk endpoint each way. What the host sends waits in a ring for
//! the application to read; what the application writes waits in another for the host to ask.
//!
//! The receiving ring has to hold at least a packet, 512 bytes at high speed, or a packet never fits.
//!
//! The host's reads end at a short packet, so a packet that's exactly full with nothing after it is
//! followed by a zero-length one, rather than leaving the host waiting for more.

use super::{Class, EndpointSpec, In, Out, Setup, Stall, Writer};
use crate::buf::ring_buffer::RingBuffer;
use crate::usb::request_type::{CLASS, IN as TO_HOST};
pub use crate::usb::serial::LineCoding;

pub const SET_LINE_CODING: u8 = 0x20;
pub const GET_LINE_CODING: u8 = 0x21;
pub const SET_CONTROL_LINE_STATE: u8 = 0x22;
pub const SEND_BREAK: u8 = 0x23;
/// The notification that says what the line's inputs are: DCD, DSR, a break, ring and errors.
pub const SERIAL_STATE: u8 = 0x20;

pub const CLASS_CDC: u8 = 0x02;
pub const SUBCLASS_ACM: u8 = 0x02;
pub const CLASS_CDC_DATA: u8 = 0x0a;
const CS_INTERFACE: u8 = 0x24;

pub const NOTIFY: usize = 0;
pub const DATA_IN: usize = 1;
pub const DATA_OUT: usize = 2;

const ENDPOINTS: [EndpointSpec; 3] = [
    EndpointSpec::interrupt(true, 16, 16),
    EndpointSpec::bulk(true),
    EndpointSpec::bulk(false),
];

/// DTR, in SET_CONTROL_LINE_STATE's wValue.
pub const DTR: u16 = 1;
/// RTS.
pub const RTS: u16 = 2;

pub struct CdcAcm<const RX: usize, const TX: usize> {
    rx: RingBuffer<RX>,
    tx: RingBuffer<TX>,
    line: LineCoding,
    control_lines: u16,
    serial_state: u16,
    notify: bool,
    breaks: u32,
    configured: bool,
    /// The last packet sent was full, so the host waits for more or a short one.
    owed_short: bool,
    first_interface: u8,
}

impl<const RX: usize, const TX: usize> Default for CdcAcm<RX, TX> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const RX: usize, const TX: usize> CdcAcm<RX, TX> {
    pub const fn new() -> Self {
        Self {
            rx: RingBuffer::new(),
            tx: RingBuffer::new(),
            line: LineCoding {
                baud: 115_200,
                data_bits: 8,
                parity: 0,
                stop_bits: 1,
            },
            control_lines: 0,
            serial_state: 0,
            notify: false,
            breaks: 0,
            configured: false,
            owed_short: false,
            first_interface: 0,
        }
    }

    /// Queues bytes for the host, as many as there's room for.
    pub fn write(&mut self, data: &[u8]) -> usize {
        self.tx.put(data)
    }

    /// Takes what the host has sent.
    pub fn read(&mut self, out: &mut [u8]) -> usize {
        self.rx.get(out)
    }

    pub fn readable(&self) -> usize {
        self.rx.len()
    }

    pub fn writable(&self) -> usize {
        self.tx.space()
    }

    /// Whether everything written has been taken by the host.
    pub fn drained(&self) -> bool {
        self.tx.is_empty() && !self.owed_short
    }

    pub fn line_coding(&self) -> LineCoding {
        self.line
    }

    pub fn control_lines(&self) -> u16 {
        self.control_lines
    }

    pub fn breaks(&self) -> u32 {
        self.breaks
    }

    pub fn is_configured(&self) -> bool {
        self.configured
    }

    /// Tells the host the line's inputs, by SERIAL_STATE on the notification endpoint: bit 0 DCD, 1 DSR,
    /// 2 a break, 3 ring.
    pub fn set_serial_state(&mut self, state: u16) {
        self.serial_state = state;
        self.notify = true;
    }

    /// CDC's 7 bytes as a line coding, or `None` if they aren't one.
    pub fn parse_line_coding(bytes: &[u8]) -> Option<LineCoding> {
        if bytes.len() != 7 {
            return None;
        }
        let stop_bits = match bytes[4] {
            0 => 1,
            2 => 2,
            // One and a half isn't a UART's.
            _ => return None,
        };
        if bytes[5] > 4 || !matches!(bytes[6], 5..=8 | 16) {
            return None;
        }
        Some(LineCoding {
            baud: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            data_bits: bytes[6],
            parity: bytes[5],
            stop_bits,
        })
    }
}

impl<const RX: usize, const TX: usize> Class for CdcAcm<RX, TX> {
    fn interfaces(&self) -> u8 {
        2
    }

    fn endpoints(&self) -> &[EndpointSpec] {
        &ENDPOINTS
    }

    fn bound(&mut self, first_interface: u8) {
        self.first_interface = first_interface;
    }

    fn descriptors(&self, out: &mut Writer<'_>) {
        let control = out.interface_number(0);
        let data = out.interface_number(1);
        out.association(0, 2, (CLASS_CDC, SUBCLASS_ACM, 0));
        out.interface(0, 0, 1, (CLASS_CDC, SUBCLASS_ACM, 0), 0);
        // Header, CDC 1.10.
        out.raw(&[5, CS_INTERFACE, 0x00, 0x10, 0x01]);
        // Call management: none, over the data interface.
        out.raw(&[5, CS_INTERFACE, 0x01, 0x00, data]);
        // ACM: line coding, control line state and serial state; SEND_BREAK.
        out.raw(&[4, CS_INTERFACE, 0x02, 0x06]);
        // Union: the control interface leads the data interface.
        out.raw(&[5, CS_INTERFACE, 0x06, control, data]);
        out.endpoint(NOTIFY);
        out.interface(1, 0, 2, (CLASS_CDC_DATA, 0, 0), 0);
        out.endpoint(DATA_OUT);
        out.endpoint(DATA_IN);
    }

    fn configured(&mut self, on: bool) {
        self.configured = on;
        self.rx.reset();
        self.tx.reset();
        self.owed_short = false;
        if !on {
            self.control_lines = 0;
        }
    }

    fn control(&mut self, setup: &Setup, data: &[u8], reply: &mut [u8]) -> Result<usize, Stall> {
        // Only the communication interface's, and only CDC's own.
        if setup.request_type & 0x60 != CLASS || setup.index & 0xff != 0 {
            return Err(Stall);
        }
        let is_in = setup.request_type & TO_HOST != 0;
        match (setup.request, is_in) {
            (SET_LINE_CODING, false) => {
                self.line = Self::parse_line_coding(data).ok_or(Stall)?;
                Ok(0)
            }
            (GET_LINE_CODING, true) => {
                reply[..7].copy_from_slice(&self.line.to_cdc());
                Ok(7)
            }
            (SET_CONTROL_LINE_STATE, false) => {
                self.control_lines = setup.value & (DTR | RTS);
                Ok(0)
            }
            (SEND_BREAK, false) => {
                self.breaks += 1;
                Ok(0)
            }
            _ => Err(Stall),
        }
    }

    fn in_packet(&mut self, endpoint: usize, buffer: &mut [u8]) -> In {
        match endpoint {
            NOTIFY if self.notify => {
                self.notify = false;
                let [state_low, state_high] = self.serial_state.to_le_bytes();
                let notification = [
                    0xa1,
                    SERIAL_STATE,
                    0,
                    0,
                    self.first_interface,
                    0,
                    2,
                    0,
                    state_low,
                    state_high,
                ];
                let length = notification.len().min(buffer.len());
                buffer[..length].copy_from_slice(&notification[..length]);
                In::Packet(length)
            }
            DATA_IN => {
                let length = self.tx.get(buffer);
                if length > 0 {
                    self.owed_short = length == buffer.len();
                    In::Packet(length)
                } else if self.owed_short {
                    self.owed_short = false;
                    In::Packet(0)
                } else {
                    In::Nak
                }
            }
            _ => In::Nak,
        }
    }

    fn out_packet(&mut self, endpoint: usize, data: &[u8]) -> Out {
        if endpoint != DATA_OUT {
            return Out::Stall;
        }
        if self.rx.space() < data.len() {
            return Out::Nak;
        }
        self.rx.put(data);
        Out::Ack
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::enumerate::{self, Class as HostClass};
    use crate::usb::serial;
    use crate::usb::{Pipes, Speed, UsbError};
    use crate::usbd::host::{DirectHost, VirtualHost};
    use crate::usbd::{Device, Identity};

    type Acm = CdcAcm<256, 256>;

    struct Bench {
        device: Device,
        acm: Acm,
        toggles: [u16; 2],
    }

    impl Bench {
        fn new() -> Self {
            let mut acm = Acm::new();
            let device = Device::new(Identity::zephyr(1, "ACM"), Speed::High, &mut [&mut acm]).unwrap();
            let mut bench = Self {
                device,
                acm,
                toggles: [0; 2],
            };
            bench.host(|host| host.attach(5)).unwrap();
            bench
        }

        fn host<R>(&mut self, f: impl FnOnce(&mut DirectHost<'_, '_, fn()>) -> R) -> R {
            let mut classes: [&mut dyn Class; 1] = [&mut self.acm];
            let mut host =
                VirtualHost::new(&mut self.device, &mut classes, (|| {}) as fn(), 3).with_toggles(self.toggles);
            let result = f(&mut host);
            self.toggles = host.toggles();
            result
        }
    }

    #[test]
    fn the_host_finds_a_serial_port_and_sets_its_line() {
        Bench::new().host(|host| {
            let info = enumerate::describe(host).unwrap();
            assert_eq!(
                (info.device.class, info.device.subclass, info.device.protocol),
                (0xef, 2, 1)
            );
            assert_eq!(info.device.usb, 0x0201);
            assert_eq!(info.product.as_str(), "ACM");
            let HostClass::CdcAcm {
                control,
                bulk_in,
                bulk_out,
                max_packet,
            } = enumerate::classify(&info)
            else {
                panic!("not CDC ACM: {:?}", enumerate::classify(&info));
            };
            assert_eq!((control, bulk_in, bulk_out, max_packet), (0, 0x82, 0x01, 512));
            host.configure(1).unwrap();
            let line = LineCoding {
                baud: 9600,
                data_bits: 7,
                parity: 2,
                stop_bits: 2,
            };
            serial::start_cdc_acm(host, control, line).unwrap();
            let mut coding = [0u8; 7];
            let setup = Setup::new(0xa1, GET_LINE_CODING, 0, 0, 7);
            assert_eq!(host.control_in(setup, &mut coding), Ok(7));
            assert_eq!(coding, line.to_cdc());
            // One and a half stop bits isn't a UART's.
            let mut odd = line.to_cdc();
            odd[4] = 1;
            assert_eq!(
                host.control_out(Setup::new(0x21, SET_LINE_CODING, 0, 0, 7), &odd),
                Err(UsbError::Stall)
            );
            // The data interface has no requests of CDC's.
            assert_eq!(
                host.control_out(Setup::new(0x21, SET_CONTROL_LINE_STATE, 3, 1, 0), &[]),
                Err(UsbError::Stall)
            );
        });
    }

    #[test]
    fn bytes_go_both_ways() {
        let mut bench = Bench::new();
        bench.host(|host| host.configure(1)).unwrap();
        assert!(bench.acm.is_configured());
        bench.acm.write(b"hello from the device");
        let mut buffer = [0u8; 512];
        assert_eq!(bench.host(|host| host.bulk_in(0x82, &mut buffer)), Ok(21));
        assert_eq!(&buffer[..21], b"hello from the device");
        // Nothing more: the host's read waits, and here gives up.
        assert_eq!(
            bench.host(|host| host.bulk_in(0x82, &mut buffer)),
            Err(UsbError::Timeout)
        );
        bench.host(|host| host.bulk_out(0x01, &[b'x'; 200])).unwrap();
        assert_eq!(bench.acm.readable(), 200);
        // More than the ring has room for waits for the application to read.
        assert_eq!(
            bench.host(|host| host.bulk_out(0x01, &[b'y'; 100])),
            Err(UsbError::Timeout)
        );
        let mut out = [0u8; 256];
        assert_eq!(bench.acm.read(&mut out), 200);
        // A packet sent again because its ACK was lost is dropped, not taken twice.
        bench.host(|host| host.out_packet(0x01, b"once", true)).unwrap();
        assert_eq!(bench.acm.read(&mut out), 4);
        // And the toggles still agree after.
        bench.host(|host| host.bulk_out(0x01, b"twice")).unwrap();
        assert_eq!(bench.acm.read(&mut out), 5);
    }

    #[test]
    fn line_codings_are_checked() {
        assert_eq!(Acm::parse_line_coding(&[0x80, 0x25, 0, 0, 0, 0, 8]).unwrap().baud, 9600);
        assert_eq!(Acm::parse_line_coding(&[0x80, 0x25, 0, 0, 0, 5, 8]), None);
        assert_eq!(Acm::parse_line_coding(&[0x80, 0x25, 0, 0, 0, 0, 9]), None);
        assert_eq!(Acm::parse_line_coding(&[0x80, 0x25, 0, 0, 0, 0]), None);
    }

    #[test]
    fn a_full_last_packet_is_followed_by_a_short_one() {
        let mut acm = Acm::new();
        acm.configured(true);
        assert_eq!(acm.write(&[7; 64]), 64);
        let mut packet = [0u8; 64];
        assert_eq!(acm.in_packet(DATA_IN, &mut packet), In::Packet(64));
        assert!(!acm.drained());
        assert_eq!(acm.in_packet(DATA_IN, &mut packet), In::Packet(0));
        assert!(acm.drained());
        assert_eq!(acm.in_packet(DATA_IN, &mut packet), In::Nak);
        // A short one needs nothing after it.
        acm.write(&[1, 2, 3]);
        assert_eq!(acm.in_packet(DATA_IN, &mut packet), In::Packet(3));
        assert_eq!(acm.in_packet(DATA_IN, &mut packet), In::Nak);
    }

    #[test]
    fn a_full_ring_naks_until_read() {
        let mut acm = CdcAcm::<8, 8>::new();
        acm.configured(true);
        assert_eq!(acm.out_packet(DATA_OUT, &[1; 6]), Out::Ack);
        assert_eq!(acm.out_packet(DATA_OUT, &[2; 6]), Out::Nak);
        let mut out = [0u8; 8];
        assert_eq!(acm.read(&mut out), 6);
        assert_eq!(acm.out_packet(DATA_OUT, &[2; 6]), Out::Ack);
        assert_eq!(acm.out_packet(NOTIFY, &[2; 1]), Out::Stall);
    }

    #[test]
    fn serial_state_is_notified_once() {
        let mut acm = Acm::new();
        acm.bound(3);
        let mut packet = [0u8; 16];
        assert_eq!(acm.in_packet(NOTIFY, &mut packet), In::Nak);
        acm.set_serial_state(0x0003);
        assert_eq!(acm.in_packet(NOTIFY, &mut packet), In::Packet(10));
        assert_eq!(&packet[..10], &[0xa1, 0x20, 0, 0, 3, 0, 2, 0, 3, 0]);
        assert_eq!(acm.in_packet(NOTIFY, &mut packet), In::Nak);
    }
}
