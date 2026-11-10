//! HID, as Zephyr's `usbd_hid`: a keyboard, with the boot protocol a PC's firmware asks for and the report
//! protocol described by its report descriptor, which for this keyboard are the same 8 bytes: modifiers, a
//! reserved byte and six keys. Reports wait in a queue for the host's next poll of the interrupt endpoint;
//! the LEDs come back by SET_REPORT.
//!
//! GET_IDLE and SET_IDLE are kept, but a report is only ever sent when the application gives one: a
//! duration's repeats of the last are *absent*.

use super::{Class, EndpointSpec, In, Setup, Stall, Writer};
use crate::usb::request_type::{CLASS, IN as TO_HOST, STANDARD};

pub const GET_REPORT: u8 = 0x01;
pub const GET_IDLE: u8 = 0x02;
pub const GET_PROTOCOL: u8 = 0x03;
pub const SET_REPORT: u8 = 0x09;
pub const SET_IDLE: u8 = 0x0a;
pub const SET_PROTOCOL: u8 = 0x0b;

pub const HID_DESCRIPTOR: u8 = 0x21;
pub const REPORT_DESCRIPTOR: u8 = 0x22;
const REPORT_INPUT: u8 = 1;
const REPORT_OUTPUT: u8 = 2;

pub const CLASS_HID: u8 = 3;
pub const SUBCLASS_BOOT: u8 = 1;
pub const PROTOCOL_KEYBOARD: u8 = 1;
/// SET_PROTOCOL's values.
pub const BOOT_PROTOCOL: u8 = 0;
pub const REPORT_PROTOCOL: u8 = 1;

pub const REPORT_LENGTH: usize = 8;

/// The boot keyboard's report descriptor, from appendix B.1 of HID 1.11: eight modifier bits, a reserved
/// byte, five LEDs and three bits of padding out, and six key codes.
pub const KEYBOARD_REPORT_DESCRIPTOR: [u8; 63] = [
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x06, // Usage (Keyboard)
    0xa1, 0x01, // Collection (Application)
    0x05, 0x07, //   Usage Page (Key Codes)
    0x19, 0xe0, //   Usage Minimum (224)
    0x29, 0xe7, //   Usage Maximum (231)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x08, //   Report Count (8)
    0x81, 0x02, //   Input (Data, Variable, Absolute): the modifiers
    0x95, 0x01, //   Report Count (1)
    0x75, 0x08, //   Report Size (8)
    0x81, 0x01, //   Input (Constant): reserved
    0x95, 0x05, //   Report Count (5)
    0x75, 0x01, //   Report Size (1)
    0x05, 0x08, //   Usage Page (LEDs)
    0x19, 0x01, //   Usage Minimum (1)
    0x29, 0x05, //   Usage Maximum (5)
    0x91, 0x02, //   Output (Data, Variable, Absolute): the LEDs
    0x95, 0x01, //   Report Count (1)
    0x75, 0x03, //   Report Size (3)
    0x91, 0x01, //   Output (Constant): padding
    0x95, 0x06, //   Report Count (6)
    0x75, 0x08, //   Report Size (8)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x65, //   Logical Maximum (101)
    0x05, 0x07, //   Usage Page (Key Codes)
    0x19, 0x00, //   Usage Minimum (0)
    0x29, 0x65, //   Usage Maximum (101)
    0x81, 0x00, //   Input (Data, Array): the keys
    0xc0, // End Collection
];

const ENDPOINTS: [EndpointSpec; 1] = [EndpointSpec::interrupt(true, REPORT_LENGTH as u16, 10)];

/// A keyboard, with room for `Q` reports waiting for the host.
pub struct Keyboard<const Q: usize> {
    queue: [[u8; REPORT_LENGTH]; Q],
    head: usize,
    queued: usize,
    last: [u8; REPORT_LENGTH],
    protocol: u8,
    /// In units of 4 ms; 0 is only on a change.
    idle: u8,
    leds: u8,
    configured: bool,
}

impl<const Q: usize> Default for Keyboard<Q> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const Q: usize> Keyboard<Q> {
    pub const fn new() -> Self {
        Self {
            queue: [[0; REPORT_LENGTH]; Q],
            head: 0,
            queued: 0,
            last: [0; REPORT_LENGTH],
            protocol: REPORT_PROTOCOL,
            idle: 0,
            leds: 0,
            configured: false,
        }
    }

    /// Queues a report for the host, or says there's no room.
    pub fn submit(&mut self, report: [u8; REPORT_LENGTH]) -> bool {
        if self.queued == Q {
            return false;
        }
        self.queue[(self.head + self.queued) % Q] = report;
        self.queued += 1;
        true
    }

    /// A key, by its usage, pressed with these modifiers, or every key let go with `None`.
    pub fn keys(modifiers: u8, usage: Option<u8>) -> [u8; REPORT_LENGTH] {
        [modifiers, 0, usage.unwrap_or(0), 0, 0, 0, 0, 0]
    }

    pub fn queued(&self) -> usize {
        self.queued
    }

    /// What the host last set the LEDs to: bit 0 Num Lock, 1 Caps Lock, 2 Scroll Lock.
    pub fn leds(&self) -> u8 {
        self.leds
    }

    pub fn protocol(&self) -> u8 {
        self.protocol
    }

    pub fn idle(&self) -> u8 {
        self.idle
    }

    pub fn is_configured(&self) -> bool {
        self.configured
    }

    fn hid_descriptor() -> [u8; 9] {
        let [length_low, length_high] = (KEYBOARD_REPORT_DESCRIPTOR.len() as u16).to_le_bytes();
        [
            9,
            HID_DESCRIPTOR,
            0x11,
            0x01,
            0,
            1,
            REPORT_DESCRIPTOR,
            length_low,
            length_high,
        ]
    }
}

impl<const Q: usize> Class for Keyboard<Q> {
    fn interfaces(&self) -> u8 {
        1
    }

    fn endpoints(&self) -> &[EndpointSpec] {
        &ENDPOINTS
    }

    fn descriptors(&self, out: &mut Writer<'_>) {
        out.interface(0, 0, 1, (CLASS_HID, SUBCLASS_BOOT, PROTOCOL_KEYBOARD), 0);
        out.raw(&Self::hid_descriptor());
        out.endpoint(0);
    }

    fn configured(&mut self, on: bool) {
        self.configured = on;
        self.head = 0;
        self.queued = 0;
        // A host that wants the boot protocol says so after every reset.
        self.protocol = REPORT_PROTOCOL;
        self.idle = 0;
    }

    fn control(&mut self, setup: &Setup, data: &[u8], reply: &mut [u8]) -> Result<usize, Stall> {
        let is_in = setup.request_type & TO_HOST != 0;
        match (setup.request_type & 0x60, setup.request, is_in) {
            (STANDARD, super::device::GET_DESCRIPTOR, true) => match (setup.value >> 8) as u8 {
                REPORT_DESCRIPTOR => {
                    reply[..KEYBOARD_REPORT_DESCRIPTOR.len()].copy_from_slice(&KEYBOARD_REPORT_DESCRIPTOR);
                    Ok(KEYBOARD_REPORT_DESCRIPTOR.len())
                }
                HID_DESCRIPTOR => {
                    reply[..9].copy_from_slice(&Self::hid_descriptor());
                    Ok(9)
                }
                _ => Err(Stall),
            },
            (CLASS, GET_REPORT, true) if (setup.value >> 8) as u8 == REPORT_INPUT => {
                reply[..REPORT_LENGTH].copy_from_slice(&self.last);
                Ok(REPORT_LENGTH)
            }
            (CLASS, SET_REPORT, false) if (setup.value >> 8) as u8 == REPORT_OUTPUT => {
                self.leds = *data.first().ok_or(Stall)?;
                Ok(0)
            }
            (CLASS, GET_IDLE, true) => {
                reply[0] = self.idle;
                Ok(1)
            }
            (CLASS, SET_IDLE, false) => {
                self.idle = (setup.value >> 8) as u8;
                Ok(0)
            }
            (CLASS, GET_PROTOCOL, true) => {
                reply[0] = self.protocol;
                Ok(1)
            }
            (CLASS, SET_PROTOCOL, false) if setup.value <= u16::from(REPORT_PROTOCOL) => {
                self.protocol = setup.value as u8;
                Ok(0)
            }
            _ => Err(Stall),
        }
    }

    fn in_packet(&mut self, _endpoint: usize, buffer: &mut [u8]) -> In {
        if self.queued == 0 || buffer.len() < REPORT_LENGTH {
            return In::Nak;
        }
        let report = self.queue[self.head];
        self.head = (self.head + 1) % Q;
        self.queued -= 1;
        self.last = report;
        buffer[..REPORT_LENGTH].copy_from_slice(&report);
        In::Packet(REPORT_LENGTH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{EV_KEY, EV_SYN, KEY_A};
    const KEY_LEFTSHIFT: u16 = 42;
    use crate::usb::enumerate::{self, Class as HostClass};
    use crate::usb::hid::{BootKeyboard, start_boot_keyboard};
    use crate::usb::{Pipes, Speed, UsbError};
    use crate::usbd::host::{DirectHost, VirtualHost};
    use crate::usbd::{Device, Identity};

    struct Bench {
        device: Device,
        keyboard: Keyboard<4>,
        toggles: [u16; 2],
    }

    impl Bench {
        fn new(speed: Speed) -> Self {
            let mut keyboard = Keyboard::new();
            let device = Device::new(Identity::zephyr(3, "Keyboard"), speed, &mut [&mut keyboard]).unwrap();
            let mut bench = Self {
                device,
                keyboard,
                toggles: [0; 2],
            };
            bench.host(|host| host.attach(1)).unwrap();
            bench
        }

        fn host<R>(&mut self, f: impl FnOnce(&mut DirectHost<'_, '_, fn()>) -> R) -> R {
            let mut classes: [&mut dyn Class; 1] = [&mut self.keyboard];
            let mut host =
                VirtualHost::new(&mut self.device, &mut classes, (|| {}) as fn(), 2).with_toggles(self.toggles);
            let result = f(&mut host);
            self.toggles = host.toggles();
            result
        }
    }

    #[test]
    fn the_host_finds_a_boot_keyboard_and_reads_its_keys() {
        for speed in [Speed::Full, Speed::High] {
            let mut bench = Bench::new(speed);
            let info = bench.host(|host| enumerate::describe(host)).unwrap();
            let HostClass::Keyboard {
                interface,
                endpoint,
                max_packet,
            } = enumerate::classify(&info)
            else {
                panic!("not a keyboard");
            };
            assert_eq!((interface, endpoint, max_packet), (0, 0x81, 8));
            let interval = info.configuration.interfaces()[0].endpoints()[0].interval;
            assert_eq!(interval, if speed == Speed::High { 7 } else { 10 });
            bench.host(|host| host.configure(1)).unwrap();
            bench.host(|host| start_boot_keyboard(host, interface)).unwrap();
            assert_eq!(bench.keyboard.protocol(), BOOT_PROTOCOL);
            // Shift, then a, then both let go.
            assert!(bench.keyboard.submit(Keyboard::<4>::keys(0x02, None)));
            assert!(bench.keyboard.submit(Keyboard::<4>::keys(0x02, Some(4))));
            assert!(bench.keyboard.submit(Keyboard::<4>::keys(0, None)));
            let mut decoder = BootKeyboard::new();
            let mut events = std::vec::Vec::new();
            let mut report = [0u8; 8];
            for _ in 0..3 {
                assert_eq!(bench.host(|host| host.bulk_in(0x81, &mut report)), Ok(8));
                decoder.report(&report, |event| events.push((event.kind, event.code, event.value)));
            }
            let keys: std::vec::Vec<_> = events.iter().filter(|e| e.0 == EV_KEY).map(|e| (e.1, e.2)).collect();
            // The host decodes a report modifiers first.
            assert_eq!(keys, [(KEY_LEFTSHIFT, 1), (KEY_A, 1), (KEY_LEFTSHIFT, 0), (KEY_A, 0)]);
            assert!(events.iter().any(|e| e.0 == EV_SYN));
            // Nothing more to say: the host's poll is NAKed.
            assert_eq!(
                bench.host(|host| host.bulk_in(0x81, &mut report)),
                Err(UsbError::Timeout)
            );
        }
    }

    #[test]
    fn report_descriptor_leds_and_idle() {
        let mut bench = Bench::new(Speed::High);
        bench.host(|host| host.configure(1)).unwrap();
        let mut bytes = [0u8; 128];
        let report = Setup::new(0x81, super::super::device::GET_DESCRIPTOR, 0x2200, 0, 128);
        assert_eq!(bench.host(|host| host.control_in(report, &mut bytes)), Ok(63));
        assert_eq!(&bytes[..63], &KEYBOARD_REPORT_DESCRIPTOR);
        let hid = Setup::new(0x81, super::super::device::GET_DESCRIPTOR, 0x2100, 0, 9);
        assert_eq!(bench.host(|host| host.control_in(hid, &mut bytes)), Ok(9));
        assert_eq!(&bytes[..9], &[9, 0x21, 0x11, 1, 0, 1, 0x22, 63, 0]);
        // Caps Lock on.
        bench
            .host(|host| host.control_out(Setup::new(0x21, SET_REPORT, 0x0200, 0, 1), &[2]))
            .unwrap();
        assert_eq!(bench.keyboard.leds(), 2);
        bench
            .host(|host| host.control_out(Setup::new(0x21, SET_IDLE, 0x7d00, 0, 0), &[]))
            .unwrap();
        assert_eq!(
            bench.host(|host| host.control_in(Setup::new(0xa1, GET_IDLE, 0, 0, 1), &mut bytes)),
            Ok(1)
        );
        assert_eq!(bytes[0], 0x7d);
        // The last report sent, when asked for.
        bench.keyboard.submit(Keyboard::<4>::keys(0, Some(5)));
        bench.host(|host| host.bulk_in(0x81, &mut bytes[..8])).unwrap();
        let get_report = Setup::new(0xa1, GET_REPORT, 0x0100, 0, 8);
        assert_eq!(bench.host(|host| host.control_in(get_report, &mut bytes)), Ok(8));
        assert_eq!(bytes[2], 5);
        // There are two protocols.
        let protocol = Setup::new(0x21, SET_PROTOCOL, 2, 0, 0);
        assert_eq!(bench.host(|host| host.control_out(protocol, &[])), Err(UsbError::Stall));
    }

    #[test]
    fn a_full_queue_says_so() {
        let mut keyboard = Keyboard::<2>::new();
        assert!(keyboard.submit([0; 8]));
        assert!(keyboard.submit([1; 8]));
        assert!(!keyboard.submit([2; 8]));
        let mut buffer = [0u8; 8];
        assert_eq!(keyboard.in_packet(0, &mut buffer), In::Packet(8));
        assert_eq!(buffer, [0; 8]);
        assert!(keyboard.submit([2; 8]));
        keyboard.in_packet(0, &mut buffer);
        assert_eq!(buffer, [1; 8]);
        keyboard.in_packet(0, &mut buffer);
        assert_eq!(buffer, [2; 8]);
        assert_eq!(keyboard.in_packet(0, &mut buffer), In::Nak);
    }
}
