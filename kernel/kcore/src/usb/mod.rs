//! USB's host side, as Zephyr's `usb/host` and `uhc` have it: a host controller, what's said to a device
//! to find out what it is, and the classes that make use of what's found. Nothing here touches hardware.
//! The controller is xHCI over [`crate::regs::Regs`] and memory both it and the CPU see; the rest is in
//! terms of [`Pipes`], which a controller's device gives, so that it's tested on the host against devices
//! that are only code.

pub mod desc;
pub mod enumerate;
pub mod hid;
pub mod hub;
pub mod msc;
pub mod serial;
pub mod xhci;

#[cfg(test)]
mod fake;

/// Why a transfer or a request didn't do what was asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UsbError {
    /// The endpoint said STALL: it's halted, or the request is one it doesn't do.
    Stall,
    /// Nothing came back in time, and the transfer was taken back.
    Timeout,
    /// Something went wrong on the wire: a CRC, babble, or more data than there was room for.
    Transaction,
    /// The device isn't there any more.
    Disconnected,
    /// No slot, no endpoint ring, or no room for another device.
    NoResources,
    /// A descriptor that doesn't hold together.
    BadDescriptor,
    /// The device answered in a way its class doesn't allow.
    Protocol,
    /// The host controller did something it shouldn't, or stopped.
    Controller,
    /// Something this host doesn't do.
    Unsupported,
}

impl UsbError {
    /// As Zephyr's errno values.
    pub const fn code(self) -> i32 {
        match self {
            UsbError::Stall => -32,         // EPIPE
            UsbError::Timeout => -116,      // ETIMEDOUT
            UsbError::Transaction => -5,    // EIO
            UsbError::Disconnected => -19,  // ENODEV
            UsbError::NoResources => -12,   // ENOMEM
            UsbError::BadDescriptor => -22, // EINVAL
            UsbError::Protocol => -71,      // EPROTO
            UsbError::Controller => -5,
            UsbError::Unsupported => -134, // ENOTSUP
        }
    }
}

/// How fast a device talks, as a port says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Speed {
    Low,
    Full,
    High,
    Super,
}

impl Speed {
    /// What EP0's packets are before the device descriptor says, which for low and full speed is a guess
    /// that the first 8 bytes of it correct.
    pub const fn initial_max_packet0(self) -> u16 {
        match self {
            Speed::Low | Speed::Full => 8,
            Speed::High => 64,
            Speed::Super => 512,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Speed::Low => "low",
            Speed::Full => "full",
            Speed::High => "high",
            Speed::Super => "super",
        }
    }
}

/// Requests every device knows, in chapter 9 of the USB 2.0 specification.
pub mod request {
    pub const GET_STATUS: u8 = 0;
    pub const CLEAR_FEATURE: u8 = 1;
    pub const SET_FEATURE: u8 = 3;
    pub const GET_DESCRIPTOR: u8 = 6;
    pub const SET_CONFIGURATION: u8 = 9;
    pub const ENDPOINT_HALT: u16 = 0;
}

/// bmRequestType's parts.
pub mod request_type {
    pub const IN: u8 = 0x80;
    pub const STANDARD: u8 = 0x00;
    pub const CLASS: u8 = 0x20;
    pub const VENDOR: u8 = 0x40;
    pub const DEVICE: u8 = 0x00;
    pub const INTERFACE: u8 = 0x01;
    pub const ENDPOINT: u8 = 0x02;
    pub const OTHER: u8 = 0x03;
}

/// The eight bytes that start a control transfer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

impl Setup {
    pub const fn new(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> Self {
        Self {
            request_type,
            request,
            value,
            index,
            length,
        }
    }

    pub const fn is_in(&self) -> bool {
        self.request_type & request_type::IN != 0
    }

    pub fn to_bytes(self) -> [u8; 8] {
        let [value_low, value_high] = self.value.to_le_bytes();
        let [index_low, index_high] = self.index.to_le_bytes();
        let [length_low, length_high] = self.length.to_le_bytes();
        [
            self.request_type,
            self.request,
            value_low,
            value_high,
            index_low,
            index_high,
            length_low,
            length_high,
        ]
    }

    pub fn from_bytes(bytes: [u8; 8]) -> Self {
        Self {
            request_type: bytes[0],
            request: bytes[1],
            value: u16::from_le_bytes([bytes[2], bytes[3]]),
            index: u16::from_le_bytes([bytes[4], bytes[5]]),
            length: u16::from_le_bytes([bytes[6], bytes[7]]),
        }
    }

    /// GET_DESCRIPTOR of a kind, by index, with a language for strings.
    pub const fn get_descriptor(kind: u8, index: u8, language: u16, length: u16) -> Self {
        Self::new(
            request_type::IN | request_type::STANDARD | request_type::DEVICE,
            request::GET_DESCRIPTOR,
            (kind as u16) << 8 | index as u16,
            language,
            length,
        )
    }

    /// GET_DESCRIPTOR of a class's descriptor, such as a hub's, which is a class request.
    pub const fn get_class_descriptor(recipient: u8, kind: u8, index: u8, length: u16) -> Self {
        Self::new(
            request_type::IN | request_type::CLASS | recipient,
            request::GET_DESCRIPTOR,
            (kind as u16) << 8 | index as u16,
            0,
            length,
        )
    }

    pub const fn set_configuration(value: u8) -> Self {
        Self::new(request_type::DEVICE, request::SET_CONFIGURATION, value as u16, 0, 0)
    }

    /// CLEAR_FEATURE(ENDPOINT_HALT), which also starts its data toggle again.
    pub const fn clear_halt(endpoint: u8) -> Self {
        Self::new(
            request_type::ENDPOINT,
            request::CLEAR_FEATURE,
            request::ENDPOINT_HALT,
            endpoint as u16,
            0,
        )
    }
}

/// What a class driver has of a device: its default control pipe and the endpoints its configuration
/// has, by address, as a controller gives them. Each call waits for its transfer to finish.
pub trait Pipes {
    /// A control transfer that reads up to `buffer`'s length, saying how much came.
    fn control_in(&mut self, setup: Setup, buffer: &mut [u8]) -> Result<usize, UsbError>;
    /// A control transfer that sends `data`, or nothing.
    fn control_out(&mut self, setup: Setup, data: &[u8]) -> Result<(), UsbError>;
    /// Reads from a bulk or interrupt endpoint until `buffer` is full or a short packet ends it.
    fn bulk_in(&mut self, endpoint: u8, buffer: &mut [u8]) -> Result<usize, UsbError>;
    /// Sends `data` to a bulk or interrupt endpoint.
    fn bulk_out(&mut self, endpoint: u8, data: &[u8]) -> Result<(), UsbError>;
    /// Clears a halt on both sides: the device's, by CLEAR_FEATURE, and the controller's.
    fn clear_halt(&mut self, endpoint: u8) -> Result<(), UsbError>;
}
