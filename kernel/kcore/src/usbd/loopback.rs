//! A loopback function, as Zephyr's `USBD_LOOPBACK_CLASS`: the "Gadget Zero"-like interface Linux's `usbtest`
//! drives. Setting 0 of its one vendor-specific interface has no endpoints, setting 1 a bulk pair and an
//! interrupt pair. What comes to an OUT endpoint is kept, a transfer at a time from the start of a buffer, and
//! its IN endpoint sends that buffer, a packet at a time, round and round; with nothing sent yet, zeros, which
//! is `usbtest`'s default pattern. Vendor request 0x5b to the device keeps what it brings, and 0x5c gives it
//! back, as `usbtest`'s control tests ask. Isochronous endpoints, Zephyr's third pair, are *absent*: nothing
//! between here and a host carries them.

use super::{Class, EndpointSpec, In, Out, Setup, Speed, Stall, Writer};
use crate::usb::request_type::VENDOR;

pub const VENDOR_OUT: u8 = 0x5b;
pub const VENDOR_IN: u8 = 0x5c;

pub const BULK_OUT: usize = 0;
pub const BULK_IN: usize = 1;
pub const INTERRUPT_OUT: usize = 2;
pub const INTERRUPT_IN: usize = 3;

/// The interrupt endpoints' packets, Zephyr's at full speed.
pub const INTERRUPT_PACKET: u16 = 64;

const ENDPOINTS: [EndpointSpec; 4] = [
    EndpointSpec::bulk(false),
    EndpointSpec::bulk(true),
    EndpointSpec::interrupt(false, INTERRUPT_PACKET, 1),
    EndpointSpec::interrupt(true, INTERRUPT_PACKET, 1),
];

/// What's been looped, for a test to look at.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Counts {
    pub bulk_out: u32,
    pub bulk_in: u32,
    pub interrupt_out: u32,
    pub interrupt_in: u32,
    pub vendor_out: u32,
    pub vendor_in: u32,
}

/// One direction's pair: a buffer filled from the OUT endpoint and sent round by the IN endpoint.
struct Loop<const N: usize> {
    buffer: [u8; N],
    /// Where the OUT transfer now coming has got to.
    written: usize,
    /// Where the IN endpoint's next packet starts.
    read: usize,
}

impl<const N: usize> Loop<N> {
    const fn new() -> Self {
        Self {
            buffer: [0; N],
            written: 0,
            read: 0,
        }
    }

    fn out(&mut self, data: &[u8], packet: usize) {
        let room = N - self.written.min(N);
        let taken = data.len().min(room);
        self.buffer[self.written..self.written + taken].copy_from_slice(&data[..taken]);
        self.written += taken;
        // A short packet ends the transfer, and the next starts at the beginning again; so does a full buffer.
        if data.len() < packet || self.written == N {
            self.written = 0;
        }
    }

    fn input(&mut self, out: &mut [u8]) -> usize {
        let length = out.len().min(N);
        for (at, byte) in out[..length].iter_mut().enumerate() {
            *byte = self.buffer[(self.read + at) % N];
        }
        self.read = (self.read + length) % N;
        length
    }
}

/// The loopback function, with `N` bytes looped through its bulk pair and its vendor requests.
pub struct Loopback<const N: usize> {
    bulk: Loop<N>,
    interrupt: Loop<{ INTERRUPT_PACKET as usize }>,
    control: [u8; N],
    control_length: usize,
    packet: usize,
    alternate: u8,
    configured: bool,
    counts: Counts,
}

impl<const N: usize> Default for Loopback<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Loopback<N> {
    pub const fn new() -> Self {
        Self {
            bulk: Loop::new(),
            interrupt: Loop::new(),
            control: [0; N],
            control_length: 0,
            packet: 64,
            alternate: 0,
            configured: false,
            counts: Counts {
                bulk_out: 0,
                bulk_in: 0,
                interrupt_out: 0,
                interrupt_in: 0,
                vendor_out: 0,
                vendor_in: 0,
            },
        }
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    fn is_on(&self) -> bool {
        self.configured && self.alternate == 1
    }
}

impl<const N: usize> Class for Loopback<N> {
    fn interfaces(&self) -> u8 {
        1
    }

    fn endpoints(&self) -> &[EndpointSpec] {
        &ENDPOINTS
    }

    fn at_speed(&mut self, speed: Speed) {
        self.packet = usize::from(EndpointSpec::bulk(true).packet_size(speed));
    }

    fn descriptors(&self, out: &mut Writer<'_>) {
        out.interface(0, 0, 0, (0xff, 0, 0), 0);
        out.interface(0, 1, 4, (0xff, 0, 0), 0);
        for endpoint in [BULK_OUT, BULK_IN, INTERRUPT_OUT, INTERRUPT_IN] {
            out.endpoint(endpoint);
        }
    }

    fn alternates(&self, _interface: u8) -> u8 {
        2
    }

    fn configured(&mut self, on: bool) {
        self.configured = on;
        self.alternate = 0;
    }

    fn set_alternate(&mut self, _interface: u8, alternate: u8) {
        self.alternate = alternate;
        self.bulk.written = 0;
        self.interrupt.written = 0;
    }

    fn vendor_request(&mut self, setup: &Setup, data: &[u8], reply: &mut [u8]) -> Option<Result<usize, Stall>> {
        if setup.request_type & 0x60 != VENDOR {
            return None;
        }
        let length = usize::from(setup.length);
        match (setup.request, setup.is_in()) {
            (VENDOR_OUT, false) => {
                if length > N || data.len() != length {
                    return Some(Err(Stall));
                }
                self.control[..length].copy_from_slice(data);
                self.control_length = length;
                self.counts.vendor_out += 1;
                Some(Ok(0))
            }
            (VENDOR_IN, true) => {
                let length = length.min(self.control_length).min(reply.len());
                reply[..length].copy_from_slice(&self.control[..length]);
                self.counts.vendor_in += 1;
                Some(Ok(length))
            }
            _ => None,
        }
    }

    fn in_packet(&mut self, endpoint: usize, buffer: &mut [u8]) -> In {
        if !self.is_on() {
            return In::Nak;
        }
        match endpoint {
            BULK_IN => {
                self.counts.bulk_in += 1;
                In::Packet(self.bulk.input(buffer))
            }
            INTERRUPT_IN => {
                self.counts.interrupt_in += 1;
                In::Packet(self.interrupt.input(buffer))
            }
            _ => In::Stall,
        }
    }

    fn out_packet(&mut self, endpoint: usize, data: &[u8]) -> Out {
        if !self.is_on() {
            return Out::Nak;
        }
        match endpoint {
            BULK_OUT => {
                self.counts.bulk_out += 1;
                self.bulk.out(data, self.packet);
                Out::Ack
            }
            INTERRUPT_OUT => {
                self.counts.interrupt_out += 1;
                self.interrupt.out(data, usize::from(INTERRUPT_PACKET));
                Out::Ack
            }
            _ => Out::Stall,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::request_type::{DEVICE, IN as TO_HOST, INTERFACE};
    use crate::usb::{Pipes, UsbError};
    use crate::usbd::host::{DirectHost, VirtualHost};
    use crate::usbd::{Device, Identity};

    struct Bench {
        device: Device,
        loopback: Loopback<1024>,
        toggles: [u16; 2],
    }

    impl Bench {
        fn new() -> Self {
            let mut loopback = Loopback::new();
            let device = Device::new(Identity::zephyr(9, "loopback"), Speed::High, &mut [&mut loopback]).unwrap();
            let mut bench = Self {
                device,
                loopback,
                toggles: [0; 2],
            };
            bench.host(|host| {
                host.attach(4).unwrap();
                host.configure(1).unwrap();
            });
            bench
        }

        fn host<R>(&mut self, f: impl FnOnce(&mut DirectHost<'_, '_, fn()>) -> R) -> R {
            let mut classes: [&mut dyn Class; 1] = [&mut self.loopback];
            let mut host =
                VirtualHost::new(&mut self.device, &mut classes, (|| {}) as fn(), 3).with_toggles(self.toggles);
            let result = f(&mut host);
            self.toggles = host.toggles();
            result
        }

        fn on(&mut self) {
            self.host(|host| host.control_out(Setup::new(INTERFACE, 11, 1, 0, 0), &[]))
                .unwrap();
        }
    }

    #[test]
    fn nothing_loops_in_setting_zero() {
        let mut bench = Bench::new();
        assert_eq!(bench.host(|host| host.bulk_out(0x01, &[1; 64])), Err(UsbError::Timeout));
        bench.on();
        bench.host(|host| host.bulk_out(0x01, &[1; 64])).unwrap();
    }

    #[test]
    fn what_goes_out_comes_back_round_and_round() {
        let mut bench = Bench::new();
        bench.on();
        let mut pattern = [0u8; 1024];
        for (at, byte) in pattern.iter_mut().enumerate() {
            *byte = (at % 63) as u8;
        }
        bench.host(|host| host.bulk_out(0x01, &pattern)).unwrap();
        let mut back = [0u8; 2048];
        assert_eq!(bench.host(|host| host.bulk_in(0x81, &mut back)), Ok(2048));
        assert_eq!(&back[..1024], &pattern[..]);
        assert_eq!(&back[1024..], &pattern[..]);
        // A short transfer ends there, and the next starts at the beginning again.
        bench.host(|host| host.bulk_out(0x01, &[9; 100])).unwrap();
        bench.host(|host| host.bulk_out(0x01, &[8; 10])).unwrap();
        let mut packet = [0u8; 512];
        bench.host(|host| host.in_packet(0x81, &mut packet)).unwrap();
        assert_eq!((&packet[..10], &packet[10..100]), (&[8; 10][..], &[9; 90][..]));
        // The interrupt pair, its own.
        bench.host(|host| host.bulk_out(0x02, &[7; 10])).unwrap();
        let mut packet = [0u8; 64];
        assert_eq!(bench.host(|host| host.bulk_in(0x82, &mut packet)), Ok(64));
        assert_eq!(&packet[..10], &[7; 10]);
    }

    #[test]
    fn vendor_requests_to_the_device_come_back() {
        let mut bench = Bench::new();
        let data: [u8; 300] = core::array::from_fn(|i| i as u8);
        bench
            .host(|host| host.control_out(Setup::new(VENDOR | DEVICE, VENDOR_OUT, 0, 0, 300), &data))
            .unwrap();
        let mut back = [0u8; 300];
        let got = bench
            .host(|host| host.control_in(Setup::new(TO_HOST | VENDOR | DEVICE, VENDOR_IN, 0, 0, 300), &mut back))
            .unwrap();
        assert_eq!((got, &back[..]), (300, &data[..]));
        // Others to the device aren't anyone's.
        assert_eq!(
            bench.host(|host| host.control_out(Setup::new(VENDOR | DEVICE, 0x5d, 0, 0, 0), &[])),
            Err(UsbError::Stall)
        );
        // Longer than it keeps: refused, and what it had is still there.
        let mut small = Loopback::<256>::new();
        let setup = Setup::new(VENDOR | DEVICE, VENDOR_OUT, 0, 0, 300);
        assert_eq!(small.vendor_request(&setup, &[1; 300], &mut []), Some(Err(Stall)));
        let setup = Setup::new(VENDOR | DEVICE, VENDOR_OUT, 0, 0, 4);
        assert_eq!(small.vendor_request(&setup, &[1; 3], &mut []), Some(Err(Stall)));
        let setup = Setup::new(TO_HOST | VENDOR | DEVICE, VENDOR_IN, 0, 0, 16);
        assert_eq!(small.vendor_request(&setup, &[], &mut [0; 16]), Some(Ok(0)));
    }
}
