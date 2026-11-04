//! Hubs, as chapter 11 of USB 2.0 has them: the hub descriptor, the class's requests, and what a port's
//! status says.

use super::request_type::{CLASS, DEVICE, IN, OTHER};
use super::{Pipes, Setup, UsbError, desc};

const GET_STATUS: u8 = 0;
const CLEAR_FEATURE: u8 = 1;
const SET_FEATURE: u8 = 3;

pub const PORT_RESET: u16 = 4;
pub const PORT_POWER: u16 = 8;
pub const C_PORT_CONNECTION: u16 = 16;
pub const C_PORT_ENABLE: u16 = 17;
pub const C_PORT_RESET: u16 = 20;

pub const STATUS_CONNECTION: u16 = 1 << 0;
pub const STATUS_ENABLE: u16 = 1 << 1;
pub const STATUS_RESET: u16 = 1 << 4;
pub const STATUS_LOW_SPEED: u16 = 1 << 9;
pub const STATUS_HIGH_SPEED: u16 = 1 << 10;
pub const CHANGE_CONNECTION: u16 = 1 << 0;
pub const CHANGE_RESET: u16 = 1 << 4;

/// The most ports a hub can have, by the width of the route string's parts.
pub const MAX_PORTS: u8 = 15;

/// What's needed of a hub's descriptor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HubDescriptor {
    pub ports: u8,
    pub characteristics: u16,
    /// In 2 ms units.
    pub power_on_to_good: u8,
}

impl HubDescriptor {
    pub fn parse(bytes: &[u8]) -> Result<Self, UsbError> {
        if bytes.len() < 7 || usize::from(bytes[0]) < 7 || usize::from(bytes[0]) > bytes.len() || bytes[1] != desc::HUB
        {
            return Err(UsbError::BadDescriptor);
        }
        let ports = bytes[2];
        if ports == 0 || ports > MAX_PORTS {
            return Err(UsbError::Unsupported);
        }
        Ok(Self {
            ports,
            characteristics: u16::from_le_bytes([bytes[3], bytes[4]]),
            power_on_to_good: bytes[5],
        })
    }

    pub fn read<P: Pipes>(pipes: &mut P) -> Result<Self, UsbError> {
        let mut bytes = [0u8; 16];
        let length = pipes.control_in(Setup::get_class_descriptor(DEVICE, desc::HUB, 0, 16), &mut bytes)?;
        Self::parse(&bytes[..length])
    }
}

/// A port's status, then what's changed.
pub fn port_status<P: Pipes>(pipes: &mut P, port: u8) -> Result<(u16, u16), UsbError> {
    let mut status = [0u8; 4];
    let length = pipes.control_in(
        Setup::new(IN | CLASS | OTHER, GET_STATUS, 0, u16::from(port), 4),
        &mut status,
    )?;
    if length != 4 {
        return Err(UsbError::Protocol);
    }
    Ok((
        u16::from_le_bytes([status[0], status[1]]),
        u16::from_le_bytes([status[2], status[3]]),
    ))
}

pub fn set_port_feature<P: Pipes>(pipes: &mut P, port: u8, feature: u16) -> Result<(), UsbError> {
    pipes.control_out(Setup::new(CLASS | OTHER, SET_FEATURE, feature, u16::from(port), 0), &[])
}

pub fn clear_port_feature<P: Pipes>(pipes: &mut P, port: u8, feature: u16) -> Result<(), UsbError> {
    pipes.control_out(
        Setup::new(CLASS | OTHER, CLEAR_FEATURE, feature, u16::from(port), 0),
        &[],
    )
}

/// A device's speed behind a full or high speed hub, from its port's status.
pub fn speed(status: u16) -> super::Speed {
    if status & STATUS_LOW_SPEED != 0 {
        super::Speed::Low
    } else if status & STATUS_HIGH_SPEED != 0 {
        super::Speed::High
    } else {
        super::Speed::Full
    }
}

/// The route string of a port of a hub that's at `route` itself, as the xHCI wants: four bits a tier.
pub fn route(parent: u32, depth: u8, port: u8) -> Result<u32, UsbError> {
    if depth >= 5 || port == 0 || port > MAX_PORTS {
        return Err(UsbError::Unsupported);
    }
    Ok(parent | u32::from(port) << (4 * depth))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_descriptors() {
        // QEMU's usb-hub.
        let hub = HubDescriptor::parse(&[0x0a, 0x29, 8, 0x0a, 0, 1, 0, 0, 0xff, 0xff]).unwrap();
        assert_eq!(hub.ports, 8);
        assert_eq!(
            HubDescriptor::parse(&[0x0a, 0x29, 8, 0, 0, 1, 0]),
            Err(UsbError::BadDescriptor)
        );
        assert_eq!(
            HubDescriptor::parse(&[7, 0x29, 0, 0, 0, 1, 0]),
            Err(UsbError::Unsupported)
        );
        assert_eq!(
            HubDescriptor::parse(&[7, 0x29, 16, 0, 0, 1, 0]),
            Err(UsbError::Unsupported)
        );
    }

    #[test]
    fn routes() {
        assert_eq!(route(0, 0, 3), Ok(3));
        assert_eq!(route(3, 1, 15), Ok(0xf3));
        assert_eq!(route(0, 5, 1), Err(UsbError::Unsupported));
        assert_eq!(route(0, 0, 16), Err(UsbError::Unsupported));
        assert_eq!(speed(STATUS_CONNECTION | STATUS_LOW_SPEED), super::super::Speed::Low);
        assert_eq!(speed(STATUS_CONNECTION), super::super::Speed::Full);
    }
}
