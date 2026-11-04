//! Descriptors, as chapter 9 of USB 2.0 lays them out. Every length is a device's word, so each is checked
//! against what actually came before anything is read by it.

use super::UsbError;

pub const DEVICE: u8 = 1;
pub const CONFIGURATION: u8 = 2;
pub const STRING: u8 = 3;
pub const INTERFACE: u8 = 4;
pub const ENDPOINT: u8 = 5;
pub const HID: u8 = 0x21;
pub const HUB: u8 = 0x29;

pub const DEVICE_LENGTH: usize = 18;
pub const CONFIGURATION_LENGTH: usize = 9;
const INTERFACE_LENGTH: usize = 9;
const ENDPOINT_LENGTH: usize = 7;

/// The most interfaces and endpoints kept of a configuration. More are passed over.
pub const MAX_INTERFACES: usize = 4;
pub const MAX_ENDPOINTS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct DeviceDescriptor {
    pub usb: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub max_packet0: u16,
    pub vendor: u16,
    pub product: u16,
    pub release: u16,
    pub manufacturer_string: u8,
    pub product_string: u8,
    pub serial_string: u8,
    pub configurations: u8,
}

impl DeviceDescriptor {
    /// EP0's packet size, from the first 8 bytes of the descriptor, which is all a device has to give
    /// before the host knows how big its packets are.
    pub fn max_packet0(head: &[u8]) -> Result<u16, UsbError> {
        if head.len() < 8 || head[1] != DEVICE {
            return Err(UsbError::BadDescriptor);
        }
        let value = head[7];
        // USB 3 gives it as a power of two, and only 9 is allowed.
        if u16::from_le_bytes([head[2], head[3]]) >= 0x0300 {
            return if value == 9 {
                Ok(512)
            } else {
                Err(UsbError::BadDescriptor)
            };
        }
        match value {
            8 | 16 | 32 | 64 => Ok(u16::from(value)),
            _ => Err(UsbError::BadDescriptor),
        }
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, UsbError> {
        if bytes.len() < DEVICE_LENGTH || usize::from(bytes[0]) < DEVICE_LENGTH || bytes[1] != DEVICE {
            return Err(UsbError::BadDescriptor);
        }
        let word = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        Ok(Self {
            usb: word(2),
            class: bytes[4],
            subclass: bytes[5],
            protocol: bytes[6],
            max_packet0: Self::max_packet0(bytes)?,
            vendor: word(8),
            product: word(10),
            release: word(12),
            manufacturer_string: bytes[14],
            product_string: bytes[15],
            serial_string: bytes[16],
            configurations: bytes[17],
        })
    }
}

/// How an endpoint moves data.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TransferKind {
    #[default]
    Control,
    Isochronous,
    Bulk,
    Interrupt,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Endpoint {
    /// The number, with bit 7 set for IN.
    pub address: u8,
    pub kind: TransferKind,
    pub max_packet: u16,
    pub interval: u8,
}

impl Endpoint {
    pub const fn is_in(&self) -> bool {
        self.address & 0x80 != 0
    }

    pub const fn number(&self) -> u8 {
        self.address & 0x0f
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Interface {
    pub number: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub endpoints: [Endpoint; MAX_ENDPOINTS],
    pub endpoint_count: usize,
}

impl Interface {
    pub fn endpoints(&self) -> &[Endpoint] {
        &self.endpoints[..self.endpoint_count]
    }

    /// The first endpoint of this kind and direction.
    pub fn find(&self, kind: TransferKind, is_in: bool) -> Option<Endpoint> {
        self.endpoints()
            .iter()
            .copied()
            .find(|e| e.kind == kind && e.is_in() == is_in)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Configuration {
    pub value: u8,
    pub attributes: u8,
    /// In units of 2 mA.
    pub max_power: u8,
    pub interfaces: [Interface; MAX_INTERFACES],
    pub interface_count: usize,
}

impl Configuration {
    pub fn interfaces(&self) -> &[Interface] {
        &self.interfaces[..self.interface_count]
    }

    /// wTotalLength, from the first 9 bytes, for the read of all of it.
    pub fn total_length(head: &[u8]) -> Result<usize, UsbError> {
        if head.len() < CONFIGURATION_LENGTH || usize::from(head[0]) < CONFIGURATION_LENGTH || head[1] != CONFIGURATION
        {
            return Err(UsbError::BadDescriptor);
        }
        let total = usize::from(u16::from_le_bytes([head[2], head[3]]));
        if total < CONFIGURATION_LENGTH {
            return Err(UsbError::BadDescriptor);
        }
        Ok(total)
    }

    /// A configuration with its interfaces and endpoints, alternate setting 0 of each. `bytes` must
    /// hold all of wTotalLength.
    pub fn parse(bytes: &[u8]) -> Result<Self, UsbError> {
        let total = Self::total_length(bytes)?;
        if total > bytes.len() {
            return Err(UsbError::BadDescriptor);
        }
        let bytes = &bytes[..total];
        let mut configuration = Configuration {
            value: bytes[5],
            attributes: bytes[7],
            max_power: bytes[8],
            ..Default::default()
        };
        // Whether the interface being read is one that's kept, and which it is.
        let mut current: Option<usize> = None;
        let mut at = usize::from(bytes[0]);
        while at < bytes.len() {
            let length = usize::from(bytes[at]);
            if length < 2 || at + length > bytes.len() {
                return Err(UsbError::BadDescriptor);
            }
            let descriptor = &bytes[at..at + length];
            match descriptor[1] {
                INTERFACE => {
                    if length < INTERFACE_LENGTH {
                        return Err(UsbError::BadDescriptor);
                    }
                    current = None;
                    let alternate = descriptor[3];
                    if alternate == 0 && configuration.interface_count < MAX_INTERFACES {
                        let index = configuration.interface_count;
                        configuration.interfaces[index] = Interface {
                            number: descriptor[2],
                            class: descriptor[5],
                            subclass: descriptor[6],
                            protocol: descriptor[7],
                            ..Default::default()
                        };
                        configuration.interface_count += 1;
                        current = Some(index);
                    }
                }
                ENDPOINT => {
                    if length < ENDPOINT_LENGTH {
                        return Err(UsbError::BadDescriptor);
                    }
                    if let Some(index) = current {
                        let interface = &mut configuration.interfaces[index];
                        if interface.endpoint_count < MAX_ENDPOINTS {
                            let kind = match descriptor[3] & 3 {
                                0 => TransferKind::Control,
                                1 => TransferKind::Isochronous,
                                2 => TransferKind::Bulk,
                                _ => TransferKind::Interrupt,
                            };
                            let max_packet = u16::from_le_bytes([descriptor[4], descriptor[5]]) & 0x7ff;
                            if max_packet == 0 {
                                return Err(UsbError::BadDescriptor);
                            }
                            interface.endpoints[interface.endpoint_count] = Endpoint {
                                address: descriptor[2] & 0x8f,
                                kind,
                                max_packet,
                                interval: descriptor[6],
                            };
                            interface.endpoint_count += 1;
                        }
                    }
                }
                _ => {}
            }
            at += length;
        }
        Ok(configuration)
    }
}

/// The first language a device's string descriptor 0 offers, which is what its other strings are read in.
pub fn first_language(bytes: &[u8]) -> Result<u16, UsbError> {
    let content = string_content(bytes)?;
    if content.len() < 2 {
        return Err(UsbError::BadDescriptor);
    }
    Ok(u16::from_le_bytes([content[0], content[1]]))
}

fn string_content(bytes: &[u8]) -> Result<&[u8], UsbError> {
    if bytes.len() < 2 || bytes[1] != STRING {
        return Err(UsbError::BadDescriptor);
    }
    let length = usize::from(bytes[0]);
    if length < 2 || length > bytes.len() || length % 2 != 0 {
        return Err(UsbError::BadDescriptor);
    }
    Ok(&bytes[2..length])
}

/// A string descriptor's UTF-16 as UTF-8, as much as fits in `out`, never splitting a character. What
/// isn't UTF-16 comes out as U+FFFD.
pub fn string(bytes: &[u8], out: &mut [u8]) -> Result<usize, UsbError> {
    let content = string_content(bytes)?;
    let units = content.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair));
    let mut written = 0;
    for c in char::decode_utf16(units) {
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        if written + c.len_utf8() > out.len() {
            break;
        }
        c.encode_utf8(&mut out[written..]);
        written += c.len_utf8();
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// QEMU's usb-storage, as `lsusb -v` shows it.
    pub const STORAGE_CONFIG: [u8; 32] = [
        9, 2, 32, 0, 1, 1, 0, 0xc0, 50, // configuration
        9, 4, 0, 0, 2, 8, 6, 0x50, 0, // interface: mass storage, SCSI, bulk only
        7, 5, 0x81, 2, 64, 0, 0, // bulk in
        7, 5, 0x02, 2, 64, 0, 0, // bulk out
    ];

    #[test]
    fn a_configuration_has_its_interfaces_and_endpoints() {
        let configuration = Configuration::parse(&STORAGE_CONFIG).unwrap();
        assert_eq!(configuration.value, 1);
        let interface = configuration.interfaces()[0];
        assert_eq!((interface.class, interface.subclass, interface.protocol), (8, 6, 0x50));
        let bulk_in = interface.find(TransferKind::Bulk, true).unwrap();
        assert_eq!((bulk_in.address, bulk_in.max_packet), (0x81, 64));
        assert_eq!(interface.find(TransferKind::Bulk, false).unwrap().address, 0x02);
        assert_eq!(interface.find(TransferKind::Interrupt, true), None);
    }

    #[test]
    fn a_descriptor_running_past_the_end_is_refused() {
        let mut bytes = STORAGE_CONFIG;
        // The last endpoint says it's longer than what's left.
        bytes[25] = 8;
        assert_eq!(Configuration::parse(&bytes), Err(UsbError::BadDescriptor));
        // wTotalLength more than came.
        let mut bytes = STORAGE_CONFIG;
        bytes[2] = 40;
        assert_eq!(Configuration::parse(&bytes), Err(UsbError::BadDescriptor));
        // A length of 0 would go round for ever.
        let mut bytes = STORAGE_CONFIG;
        bytes[9] = 0;
        assert_eq!(Configuration::parse(&bytes), Err(UsbError::BadDescriptor));
        // An endpoint too short to be one.
        let mut bytes = STORAGE_CONFIG;
        bytes[18] = 4;
        assert_eq!(Configuration::parse(&bytes), Err(UsbError::BadDescriptor));
    }

    #[test]
    fn wtotallength_is_only_what_the_descriptor_says() {
        // More bytes than wTotalLength: the rest isn't read as part of it.
        let mut bytes = [0u8; 40];
        bytes[..32].copy_from_slice(&STORAGE_CONFIG);
        bytes[32..].copy_from_slice(&[7, 5, 0x83, 3, 8, 0, 10, 0]);
        let configuration = Configuration::parse(&bytes).unwrap();
        assert_eq!(configuration.interfaces()[0].endpoint_count, 2);
        assert_eq!(
            Configuration::total_length(&[9, 2, 8, 0, 1, 1, 0, 0, 0]),
            Err(UsbError::BadDescriptor)
        );
        assert_eq!(
            Configuration::total_length(&[9, 4, 32, 0]),
            Err(UsbError::BadDescriptor)
        );
    }

    #[test]
    fn only_alternate_setting_zero_is_kept() {
        let bytes = [
            9, 2, 43, 0, 1, 1, 0, 0x80, 50, //
            9, 4, 0, 0, 1, 3, 1, 1, 0, // boot keyboard
            9, 0x21, 0x11, 1, 0, 1, 0x22, 63, 0, // HID descriptor, passed over
            7, 5, 0x81, 3, 8, 0, 10, // interrupt in
            9, 4, 0, 1, 0, 0xff, 0, 0, 0, // alternate 1, not kept
        ];
        let configuration = Configuration::parse(&bytes).unwrap();
        assert_eq!(configuration.interface_count, 1);
        let endpoint = configuration.interfaces()[0]
            .find(TransferKind::Interrupt, true)
            .unwrap();
        assert_eq!((endpoint.max_packet, endpoint.interval), (8, 10));
    }

    #[test]
    fn device_descriptors() {
        let bytes = [18, 1, 0x00, 0x02, 0, 0, 0, 64, 0x46, 0x06, 0x01, 0x00, 0, 0, 1, 2, 3, 1];
        let device = DeviceDescriptor::parse(&bytes).unwrap();
        assert_eq!((device.vendor, device.product, device.max_packet0), (0x0646, 1, 64));
        assert_eq!(device.product_string, 2);
        assert_eq!(DeviceDescriptor::parse(&bytes[..17]), Err(UsbError::BadDescriptor));
        let mut wrong = bytes;
        wrong[7] = 7;
        assert_eq!(DeviceDescriptor::parse(&wrong), Err(UsbError::BadDescriptor));
        let mut super_speed = bytes;
        super_speed[3] = 3;
        super_speed[7] = 9;
        assert_eq!(DeviceDescriptor::parse(&super_speed).unwrap().max_packet0, 512);
        let mut short = bytes;
        short[0] = 9;
        assert_eq!(DeviceDescriptor::parse(&short), Err(UsbError::BadDescriptor));
    }

    #[test]
    fn strings_are_utf16() {
        let mut out = [0; 16];
        let bytes = [10, 3, b'Q', 0, b'E', 0, b'M', 0, 0xe9, 0];
        let length = string(&bytes, &mut out).unwrap();
        assert_eq!(core::str::from_utf8(&out[..length]).unwrap(), "QEMé");
        // Never more than bLength, whatever came after it.
        let length = string(&[6, 3, b'a', 0, b'b', 0, b'c', 0], &mut out).unwrap();
        assert_eq!(&out[..length], b"ab");
        // A bLength longer than what came is refused, as is an odd one.
        assert_eq!(string(&[12, 3, b'a', 0], &mut out), Err(UsbError::BadDescriptor));
        assert_eq!(string(&[3, 3, b'a', 0], &mut out), Err(UsbError::BadDescriptor));
        // Never more than there's room for, nor half a character.
        let length = string(&bytes, &mut out[..4]).unwrap();
        assert_eq!(&out[..length], b"QEM");
        assert_eq!(first_language(&[4, 3, 0x09, 0x04]), Ok(0x0409));
        assert_eq!(first_language(&[2, 3]), Err(UsbError::BadDescriptor));
    }
}
