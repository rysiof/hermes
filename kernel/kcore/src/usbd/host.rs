//! The host's end of a virtual bus, as Zephyr's `uhc_virtual` is: transfers split into the packets a host
//! controller would send, each handed straight to a [`Device`] in the same program. It's
//! [`crate::usb::Pipes`], so the host side's own class drivers, written against QEMU's devices, drive
//! this side's classes through it.
//!
//! The host keeps its own data toggles and checks the device's against them, as a controller would.
//! What a NAK does is the caller's: [`VirtualHost::new`] is given how to wait for the device, and how many
//! times, before a transfer is given up as timed out.

use super::{Class, Device, In, Out, Setup};
use crate::usb::{Pipes, UsbError};

/// The most packets one transfer waits through NAKs for, by default.
pub const PATIENCE: usize = 1000;

pub struct VirtualHost<'a, 'b, W: FnMut()> {
    device: &'a mut Device,
    classes: &'a mut [&'b mut dyn Class],
    /// Called after each NAK, before trying again.
    wait: W,
    patience: usize,
    /// The host's idea of each endpoint's next toggle, OUT then IN.
    toggles: [u16; 2],
}

fn way(address: u8) -> usize {
    usize::from(address >> 7)
}

impl<'a, 'b, W: FnMut()> VirtualHost<'a, 'b, W> {
    pub fn new(device: &'a mut Device, classes: &'a mut [&'b mut dyn Class], wait: W, patience: usize) -> Self {
        Self {
            device,
            classes,
            wait,
            patience,
            toggles: [0; 2],
        }
    }

    /// The host's toggles, to go on with in another `VirtualHost` of the same device.
    pub fn toggles(&self) -> [u16; 2] {
        self.toggles
    }

    pub fn with_toggles(mut self, toggles: [u16; 2]) -> Self {
        self.toggles = toggles;
        self
    }

    pub fn device(&mut self) -> &mut Device {
        self.device
    }

    pub fn classes(&mut self) -> &mut [&'b mut dyn Class] {
        self.classes
    }

    /// A bus reset, then SET_ADDRESS, as a host does when a device is plugged in.
    pub fn attach(&mut self, address: u8) -> Result<(), UsbError> {
        self.device.reset(self.classes);
        self.toggles = [0; 2];
        self.control_out(Setup::new(0, super::device::SET_ADDRESS, u16::from(address), 0, 0), &[])?;
        if self.device.address() != address {
            return Err(UsbError::Protocol);
        }
        Ok(())
    }

    /// SET_CONFIGURATION, which starts every endpoint's toggle again on both sides.
    pub fn configure(&mut self, value: u8) -> Result<(), UsbError> {
        self.control_out(Setup::set_configuration(value), &[])?;
        self.toggles = [0; 2];
        Ok(())
    }

    fn data1(&self, address: u8) -> bool {
        self.toggles[way(address)] & 1 << (address & 0x0f) != 0
    }

    fn flip(&mut self, address: u8) {
        self.toggles[way(address)] ^= 1 << (address & 0x0f);
    }

    /// Forgets an endpoint's toggle, as after its halt is cleared or its interface set again.
    pub fn restart(&mut self, address: u8) {
        self.toggles[way(address)] &= !(1 << (address & 0x0f));
    }

    fn packet_size(&self, address: u8) -> Result<usize, UsbError> {
        self.device
            .packet_size(self.classes, address)
            .map(usize::from)
            .ok_or(UsbError::Protocol)
    }

    /// One OUT packet, sent until it's taken. With `lose_ack`, the device's ACK is lost on the way back, and
    /// the host sends it again with the same toggle, which the device should drop.
    pub fn out_packet(&mut self, address: u8, data: &[u8], lose_ack: bool) -> Result<(), UsbError> {
        let mut tries = 0;
        loop {
            let data1 = self.data1(address);
            match self.device.out_packet(self.classes, address, data, Some(data1)) {
                Out::Ack if lose_ack => {
                    let again = self.device.out_packet(self.classes, address, data, Some(data1));
                    if again != Out::Ack {
                        return Err(UsbError::Transaction);
                    }
                    self.flip(address);
                    return Ok(());
                }
                Out::Ack => {
                    self.flip(address);
                    return Ok(());
                }
                Out::Stall => return Err(UsbError::Stall),
                Out::Nak => {
                    tries += 1;
                    if tries > self.patience {
                        return Err(UsbError::Timeout);
                    }
                    (self.wait)();
                }
            }
        }
    }

    /// One IN packet, asked for until something comes, its toggle checked against the host's.
    pub fn in_packet(&mut self, address: u8, buffer: &mut [u8]) -> Result<usize, UsbError> {
        let mut tries = 0;
        loop {
            let data1 = self.device.data1(address);
            match self.device.in_packet(self.classes, address, buffer) {
                In::Packet(length) => {
                    if data1 != self.data1(address) {
                        // A toggle the host doesn't expect: the packet's one it's already had.
                        return Err(UsbError::Transaction);
                    }
                    self.flip(address);
                    return Ok(length);
                }
                In::Stall => return Err(UsbError::Stall),
                In::Nak => {
                    tries += 1;
                    if tries > self.patience {
                        return Err(UsbError::Timeout);
                    }
                    (self.wait)();
                }
            }
        }
    }
}

impl<W: FnMut()> Pipes for VirtualHost<'_, '_, W> {
    fn control_in(&mut self, setup: Setup, buffer: &mut [u8]) -> Result<usize, UsbError> {
        self.device.setup(self.classes, setup.to_bytes());
        let wanted = usize::from(setup.length).min(buffer.len());
        let mut packet = [0u8; super::device::MAX_PACKET0 as usize];
        let mut total = 0;
        if setup.length > 0 {
            loop {
                match self.device.control_in(&mut packet) {
                    In::Packet(length) => {
                        if total + length > wanted {
                            return Err(UsbError::Transaction);
                        }
                        buffer[total..total + length].copy_from_slice(&packet[..length]);
                        total += length;
                        if length < packet.len() || total == usize::from(setup.length) {
                            break;
                        }
                    }
                    In::Stall => return Err(UsbError::Stall),
                    In::Nak => (self.wait)(),
                }
            }
        }
        match self.device.control_out(self.classes, &[]) {
            Out::Ack => Ok(total),
            _ => Err(UsbError::Stall),
        }
    }

    fn control_out(&mut self, setup: Setup, data: &[u8]) -> Result<(), UsbError> {
        self.device.setup(self.classes, setup.to_bytes());
        for chunk in data.chunks(usize::from(super::device::MAX_PACKET0)) {
            if self.device.control_out(self.classes, chunk) != Out::Ack {
                return Err(UsbError::Stall);
            }
        }
        let mut packet = [0u8; super::device::MAX_PACKET0 as usize];
        match self.device.control_in(&mut packet) {
            In::Packet(0) => Ok(()),
            In::Packet(_) => Err(UsbError::Protocol),
            _ => Err(UsbError::Stall),
        }
    }

    fn bulk_in(&mut self, endpoint: u8, buffer: &mut [u8]) -> Result<usize, UsbError> {
        let size = self.packet_size(endpoint)?;
        let mut packet = [0u8; 1024];
        let mut total = 0;
        loop {
            let length = self.in_packet(endpoint, &mut packet[..size])?;
            if total + length > buffer.len() {
                // Babble: more than the transfer had room for.
                return Err(UsbError::Transaction);
            }
            buffer[total..total + length].copy_from_slice(&packet[..length]);
            total += length;
            if length < size || total == buffer.len() {
                return Ok(total);
            }
        }
    }

    fn bulk_out(&mut self, endpoint: u8, data: &[u8]) -> Result<(), UsbError> {
        let size = self.packet_size(endpoint)?;
        if data.is_empty() {
            return self.out_packet(endpoint, &[], false);
        }
        for chunk in data.chunks(size) {
            self.out_packet(endpoint, chunk, false)?;
        }
        Ok(())
    }

    fn clear_halt(&mut self, endpoint: u8) -> Result<(), UsbError> {
        self.control_out(Setup::clear_halt(endpoint), &[])?;
        self.restart(endpoint);
        Ok(())
    }
}
