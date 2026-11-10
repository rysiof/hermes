//! Writing descriptors: a class's interfaces and endpoints, numbered as the device placed them, into a
//! configuration descriptor that the device starts and finishes.

use super::{EndpointSpec, MAX_CLASS_ENDPOINTS, Speed};
use crate::usb::desc::{CONFIGURATION, ENDPOINT, INTERFACE};

pub const DEVICE_QUALIFIER: u8 = 6;
pub const OTHER_SPEED_CONFIGURATION: u8 = 7;
pub const INTERFACE_ASSOCIATION: u8 = 11;
pub const BOS: u8 = 15;
pub const DEVICE_CAPABILITY: u8 = 16;
/// A device capability's type: USB 2.0's extension, which says whether it does LPM.
pub const USB_20_EXTENSION: u8 = 2;

/// Descriptors going into a buffer. What doesn't fit is noted, not written, so that a configuration too
/// big for the buffer is found when it's built rather than sent cut short.
pub struct Writer<'a> {
    bytes: &'a mut [u8],
    length: usize,
    overflow: bool,
    speed: Speed,
    first_interface: u8,
    addresses: [u8; MAX_CLASS_ENDPOINTS],
    specs: [EndpointSpec; MAX_CLASS_ENDPOINTS],
    first_string: u8,
}

impl<'a> Writer<'a> {
    pub fn new(bytes: &'a mut [u8], speed: Speed) -> Self {
        Self {
            bytes,
            length: 0,
            overflow: false,
            speed,
            first_interface: 0,
            addresses: [0; MAX_CLASS_ENDPOINTS],
            specs: [EndpointSpec::bulk(false); MAX_CLASS_ENDPOINTS],
            first_string: 0,
        }
    }

    /// What follows is a class's, whose interfaces start at `first_interface`, whose endpoints are at
    /// `addresses` and whose strings start at `first_string`.
    pub fn begin_class(&mut self, first_interface: u8, specs: &[EndpointSpec], addresses: &[u8], first_string: u8) {
        self.first_interface = first_interface;
        self.specs[..specs.len()].copy_from_slice(specs);
        self.addresses[..addresses.len()].copy_from_slice(addresses);
        self.first_string = first_string;
    }

    pub fn speed(&self) -> Speed {
        self.speed
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub fn overflowed(&self) -> bool {
        self.overflow
    }

    pub fn bytes(&mut self) -> &mut [u8] {
        &mut self.bytes[..self.length]
    }

    pub fn raw(&mut self, data: &[u8]) {
        if self.overflow || self.length + data.len() > self.bytes.len() {
            self.overflow = true;
            return;
        }
        self.bytes[self.length..self.length + data.len()].copy_from_slice(data);
        self.length += data.len();
    }

    /// The bus's number for an interface of the class's.
    pub fn interface_number(&self, interface: u8) -> u8 {
        self.first_interface + interface
    }

    /// The bus's address for an endpoint of the class's, by its index.
    pub fn endpoint_address(&self, endpoint: usize) -> u8 {
        self.addresses[endpoint]
    }

    /// The device's index for a string of the class's.
    pub fn string(&self, index: u8) -> u8 {
        self.first_string + index
    }

    pub fn interface(&mut self, interface: u8, alternate: u8, endpoints: u8, class: (u8, u8, u8), string: u8) {
        let number = self.interface_number(interface);
        self.raw(&[
            9, INTERFACE, number, alternate, endpoints, class.0, class.1, class.2, string,
        ]);
    }

    /// An interface association: `count` interfaces from `first` are one function, as CDC's two are.
    pub fn association(&mut self, first: u8, count: u8, class: (u8, u8, u8)) {
        let first = self.interface_number(first);
        self.raw(&[8, INTERFACE_ASSOCIATION, first, count, class.0, class.1, class.2, 0]);
    }

    pub fn endpoint(&mut self, endpoint: usize) {
        let spec = self.specs[endpoint];
        let [size_low, size_high] = spec.packet_size(self.speed).to_le_bytes();
        let attributes = match spec.kind {
            super::TransferKind::Control => 0,
            super::TransferKind::Isochronous => 1,
            super::TransferKind::Bulk => 2,
            super::TransferKind::Interrupt => 3,
        };
        let address = self.addresses[endpoint];
        self.raw(&[
            7,
            ENDPOINT,
            address,
            attributes,
            size_low,
            size_high,
            spec.interval(self.speed),
        ]);
    }

    /// Fills in a configuration descriptor's header, at the start, once everything after it is written.
    pub fn finish_configuration(&mut self, kind: u8, interfaces: u8, value: u8, attributes: u8, max_power: u8) {
        if self.overflow || self.length < 9 {
            return;
        }
        let [total_low, total_high] = (self.length as u16).to_le_bytes();
        self.bytes[..9].copy_from_slice(&[
            9, kind, total_low, total_high, interfaces, value, 0, attributes, max_power,
        ]);
    }
}

/// A configuration descriptor's header, before its total is known.
pub const CONFIGURATION_HEADER: [u8; 9] = [9, CONFIGURATION, 0, 0, 0, 0, 0, 0, 0];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usbd::TransferKind;

    #[test]
    fn endpoints_have_their_speeds_sizes_and_intervals() {
        let mut bytes = [0u8; 32];
        let specs = [EndpointSpec::bulk(true), EndpointSpec::interrupt(true, 8, 10)];
        let mut out = Writer::new(&mut bytes, Speed::High);
        out.begin_class(2, &specs, &[0x81, 0x82], 4);
        out.endpoint(0);
        out.endpoint(1);
        assert_eq!(out.bytes(), &[7, 5, 0x81, 2, 0, 2, 0, 7, 5, 0x82, 3, 8, 0, 7]);
        let mut bytes = [0u8; 32];
        let mut out = Writer::new(&mut bytes, Speed::Full);
        out.begin_class(2, &specs, &[0x81, 0x82], 4);
        out.endpoint(0);
        out.endpoint(1);
        assert_eq!(out.bytes(), &[7, 5, 0x81, 2, 64, 0, 0, 7, 5, 0x82, 3, 8, 0, 10]);
        assert_eq!(out.interface_number(1), 3);
        assert_eq!(out.string(1), 5);
        assert_eq!(specs[0].kind, TransferKind::Bulk);
    }

    #[test]
    fn a_high_speed_interval_is_the_power_of_two_no_longer_than_asked() {
        let every = |ms| EndpointSpec::interrupt(true, 8, ms).interval(Speed::High);
        // 1 ms is 8 microframes, 2^3, which bInterval says as 4.
        assert_eq!(every(1), 4);
        // 10 ms is 80 microframes: 64 is the most that's no longer.
        assert_eq!(every(10), 7);
        assert_eq!(every(255), 11);
    }

    #[test]
    fn what_does_not_fit_is_noted() {
        let mut bytes = [0u8; 10];
        let mut out = Writer::new(&mut bytes, Speed::Full);
        out.raw(&CONFIGURATION_HEADER);
        out.interface(0, 0, 0, (0xff, 0, 0), 0);
        assert!(out.overflowed());
        assert_eq!(out.len(), 9);
    }
}
