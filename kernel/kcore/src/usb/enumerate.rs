//! What's asked of a device once it has an address: its descriptors, its strings, and which class driver
//! it's for. Choosing a configuration is the last step, after the controller has its endpoints ready.

use super::desc::{self, Configuration, DeviceDescriptor, Interface, TransferKind};
use super::{Pipes, Setup, UsbError};

/// The most of a configuration descriptor read. QEMU's devices have less than 100 bytes.
pub const CONFIGURATION_MAX: usize = 512;
/// The most of a string kept.
pub const NAME_MAX: usize = 32;

/// A string from the device, as UTF-8.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Name {
    bytes: [u8; NAME_MAX],
    length: usize,
}

impl Name {
    pub const fn empty() -> Self {
        Self {
            bytes: [0; NAME_MAX],
            length: 0,
        }
    }

    pub fn as_str(&self) -> &str {
        // Only ever written whole characters at a time, by `desc::string`.
        core::str::from_utf8(&self.bytes[..self.length]).unwrap_or("")
    }
}

impl Default for Name {
    fn default() -> Self {
        Self::empty()
    }
}

/// Everything learnt of a device.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct DeviceInfo {
    pub device: DeviceDescriptor,
    pub configuration: Configuration,
    pub manufacturer: Name,
    pub product: Name,
    pub serial: Name,
}

/// Reads the device's descriptor, its first configuration, and its strings. A string the device won't
/// give is left empty rather than failing it all, as plenty of devices have broken ones.
pub fn describe<P: Pipes>(pipes: &mut P) -> Result<DeviceInfo, UsbError> {
    let mut bytes = [0u8; desc::DEVICE_LENGTH];
    let length = pipes.control_in(
        Setup::get_descriptor(desc::DEVICE, 0, 0, desc::DEVICE_LENGTH as u16),
        &mut bytes,
    )?;
    let device = DeviceDescriptor::parse(&bytes[..length])?;
    if device.configurations == 0 {
        return Err(UsbError::BadDescriptor);
    }

    let mut configuration = [0u8; CONFIGURATION_MAX];
    let head = pipes.control_in(
        Setup::get_descriptor(desc::CONFIGURATION, 0, 0, desc::CONFIGURATION_LENGTH as u16),
        &mut configuration[..desc::CONFIGURATION_LENGTH],
    )?;
    let total = Configuration::total_length(&configuration[..head])?;
    if total > CONFIGURATION_MAX {
        return Err(UsbError::Unsupported);
    }
    let length = pipes.control_in(
        Setup::get_descriptor(desc::CONFIGURATION, 0, 0, total as u16),
        &mut configuration[..total],
    )?;
    let configuration = Configuration::parse(&configuration[..length])?;

    let mut info = DeviceInfo {
        device,
        configuration,
        ..Default::default()
    };
    if device.manufacturer_string != 0 || device.product_string != 0 || device.serial_string != 0 {
        let mut languages = [0u8; 4];
        if let Ok(length) = pipes.control_in(Setup::get_descriptor(desc::STRING, 0, 0, 4), &mut languages)
            && let Ok(language) = desc::first_language(&languages[..length])
        {
            info.manufacturer = name(pipes, device.manufacturer_string, language);
            info.product = name(pipes, device.product_string, language);
            info.serial = name(pipes, device.serial_string, language);
        }
    }
    Ok(info)
}

fn name<P: Pipes>(pipes: &mut P, index: u8, language: u16) -> Name {
    let mut out = Name::empty();
    if index == 0 {
        return out;
    }
    let mut bytes = [0u8; 255];
    if let Ok(length) = pipes.control_in(Setup::get_descriptor(desc::STRING, index, language, 255), &mut bytes)
        && let Ok(written) = desc::string(&bytes[..length], &mut out.bytes)
    {
        out.length = written;
    }
    out
}

/// Which class driver takes a device, and with what of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    /// Bulk-Only Transport, SCSI's transparent command set.
    MassStorage { interface: u8, bulk_in: u8, bulk_out: u8 },
    /// A keyboard's boot protocol.
    Keyboard {
        interface: u8,
        endpoint: u8,
        max_packet: u16,
    },
    /// FTDI's FT232, which is what QEMU's `usb-serial` is.
    Ftdi { bulk_in: u8, bulk_out: u8, max_packet: u16 },
    /// CDC's abstract control model: a modem, or anything that looks like a serial port.
    CdcAcm {
        control: u8,
        bulk_in: u8,
        bulk_out: u8,
        max_packet: u16,
    },
    /// A hub, with its status change endpoint.
    Hub { endpoint: u8 },
    /// Nothing here drives it.
    Unknown,
}

pub const CLASS_HID: u8 = 3;
pub const CLASS_MASS_STORAGE: u8 = 8;
pub const CLASS_HUB: u8 = 9;
pub const CLASS_CDC: u8 = 2;
pub const CLASS_CDC_DATA: u8 = 0x0a;
pub const FTDI_VENDOR: u16 = 0x0403;
/// FT232, FT232R and FT2232, which talk the same way on one port.
pub const FTDI_PRODUCTS: [u16; 3] = [0x6001, 0x6010, 0x6014];

/// Matches a device's interfaces against the class drivers there are, first by its IDs, then by interface.
pub fn classify(info: &DeviceInfo) -> Class {
    let interfaces = info.configuration.interfaces();
    if info.device.vendor == FTDI_VENDOR
        && FTDI_PRODUCTS.contains(&info.device.product)
        && let Some(first) = interfaces.first()
        && let (Some(bulk_in), Some(bulk_out)) = (
            first.find(TransferKind::Bulk, true),
            first.find(TransferKind::Bulk, false),
        )
    {
        return Class::Ftdi {
            bulk_in: bulk_in.address,
            bulk_out: bulk_out.address,
            max_packet: bulk_in.max_packet,
        };
    }
    for interface in interfaces {
        match (interface.class, interface.subclass, interface.protocol) {
            // SCSI transparent, Bulk-Only.
            (CLASS_MASS_STORAGE, 0x06, 0x50) => {
                if let (Some(bulk_in), Some(bulk_out)) = (
                    interface.find(TransferKind::Bulk, true),
                    interface.find(TransferKind::Bulk, false),
                ) {
                    return Class::MassStorage {
                        interface: interface.number,
                        bulk_in: bulk_in.address,
                        bulk_out: bulk_out.address,
                    };
                }
            }
            // Boot interface, keyboard.
            (CLASS_HID, 1, 1) => {
                if let Some(endpoint) = interface.find(TransferKind::Interrupt, true) {
                    return Class::Keyboard {
                        interface: interface.number,
                        endpoint: endpoint.address,
                        max_packet: endpoint.max_packet,
                    };
                }
            }
            (CLASS_HUB, _, _) => {
                if let Some(endpoint) = interface.find(TransferKind::Interrupt, true) {
                    return Class::Hub {
                        endpoint: endpoint.address,
                    };
                }
            }
            // Abstract control model, with its data interface somewhere after.
            (CLASS_CDC, 0x02, _) => {
                if let Some(data) = data_interface(interfaces)
                    && let (Some(bulk_in), Some(bulk_out)) = (
                        data.find(TransferKind::Bulk, true),
                        data.find(TransferKind::Bulk, false),
                    )
                {
                    return Class::CdcAcm {
                        control: interface.number,
                        bulk_in: bulk_in.address,
                        bulk_out: bulk_out.address,
                        max_packet: bulk_in.max_packet,
                    };
                }
            }
            _ => {}
        }
    }
    Class::Unknown
}

fn data_interface(interfaces: &[Interface]) -> Option<&Interface> {
    interfaces.iter().find(|interface| interface.class == CLASS_CDC_DATA)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::fake::{Descriptors, FakeDevice};

    #[test]
    fn a_device_is_described_by_what_it_says() {
        let mut device = FakeDevice::new(Descriptors::storage());
        let info = describe(&mut device).unwrap();
        assert_eq!(info.device.vendor, 0x46f4);
        assert_eq!(info.product.as_str(), "QEMU USB HARDDRIVE");
        assert_eq!(info.manufacturer.as_str(), "QEMU");
        assert_eq!(info.serial.as_str(), "1-0000:00:02.0-1");
        assert_eq!(
            classify(&info),
            Class::MassStorage {
                interface: 0,
                bulk_in: 0x81,
                bulk_out: 0x02
            }
        );
    }

    #[test]
    fn the_configuration_is_read_twice_for_its_length() {
        let mut device = FakeDevice::new(Descriptors::storage());
        describe(&mut device).unwrap();
        let lengths: std::vec::Vec<u16> = device
            .requests
            .iter()
            .filter(|setup| setup.value >> 8 == u16::from(desc::CONFIGURATION))
            .map(|setup| setup.length)
            .collect();
        assert_eq!(lengths, [9, 32]);
    }

    #[test]
    fn strings_that_fail_leave_names_empty() {
        let mut descriptors = Descriptors::storage();
        descriptors.strings_stall = true;
        let info = describe(&mut FakeDevice::new(descriptors)).unwrap();
        assert_eq!(info.product.as_str(), "");
        assert_eq!(info.device.product, 1);
    }

    #[test]
    fn a_device_giving_less_than_it_says_is_refused() {
        let mut descriptors = Descriptors::storage();
        descriptors.config_short_by = 7;
        assert_eq!(
            describe(&mut FakeDevice::new(descriptors)),
            Err(UsbError::BadDescriptor)
        );
        let mut descriptors = Descriptors::storage();
        descriptors.device_short_by = 1;
        assert_eq!(
            describe(&mut FakeDevice::new(descriptors)),
            Err(UsbError::BadDescriptor)
        );
    }

    #[test]
    fn the_classes() {
        let keyboard = describe(&mut FakeDevice::new(Descriptors::keyboard())).unwrap();
        assert_eq!(
            classify(&keyboard),
            Class::Keyboard {
                interface: 0,
                endpoint: 0x81,
                max_packet: 8
            }
        );
        let serial = describe(&mut FakeDevice::new(Descriptors::ftdi())).unwrap();
        assert_eq!(
            classify(&serial),
            Class::Ftdi {
                bulk_in: 0x81,
                bulk_out: 0x02,
                max_packet: 64
            }
        );
        let acm = describe(&mut FakeDevice::new(Descriptors::cdc_acm())).unwrap();
        assert_eq!(
            classify(&acm),
            Class::CdcAcm {
                control: 0,
                bulk_in: 0x82,
                bulk_out: 0x03,
                max_packet: 64
            }
        );
        let hub = describe(&mut FakeDevice::new(Descriptors::hub())).unwrap();
        assert_eq!(classify(&hub), Class::Hub { endpoint: 0x81 });
        // A keyboard that isn't a boot keyboard isn't taken as one.
        let mut descriptors = Descriptors::keyboard();
        descriptors.config[15] = 0;
        let report_only = describe(&mut FakeDevice::new(descriptors)).unwrap();
        assert_eq!(classify(&report_only), Class::Unknown);
    }
}
