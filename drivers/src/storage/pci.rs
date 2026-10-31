//! Just enough PCI Express to find a device on the first bus and map its first register block,
//! through the configuration space the devicetree's `pci-host-ecam-generic` node describes.

use hermes_dt::labels::pcie as node;

const ECAM: usize = node::REG_ADDR;
const SLOTS: usize = 32;
const FUNCTION_SPACE: usize = 4096;
const SLOT_SPACE: usize = 8 * FUNCTION_SPACE;

const ID: usize = 0x00;
const COMMAND: usize = 0x04;
const BAR0: usize = 0x10;
const COMMAND_IO: u16 = 1 << 0;
const COMMAND_MEMORY: u16 = 1 << 1;
const BAR_64_BIT: u32 = 0b100;

/// A device on bus 0.
#[derive(Clone, Copy)]
pub struct Device {
    config: usize,
}

fn read(address: usize) -> u32 {
    // SAFETY: inside the configuration space the devicetree gives, which is device memory, and
    // reading an absent function just returns all ones.
    unsafe { (address as *const u32).read_volatile() }
}

fn write(address: usize, value: u32) {
    // SAFETY: as in `read`, on a device the kernel is taking charge of.
    unsafe { (address as *mut u32).write_volatile(value) }
}

/// Finds the first device with this ID.
pub fn find(vendor: u16, device: u16) -> Option<Device> {
    let wanted = u32::from(device) << 16 | u32::from(vendor);
    (0..SLOTS).find_map(|slot| {
        let config = ECAM + slot * SLOT_SPACE;
        (read(config + ID) == wanted).then_some(Device { config })
    })
}

/// The function at this place on bus 0, if it's the one wanted.
pub fn at(slot: usize, function: usize, vendor: u16, device: u16) -> Option<Device> {
    let config = ECAM + slot * SLOT_SPACE + function * FUNCTION_SPACE;
    (read(config + ID) == u32::from(device) << 16 | u32::from(vendor)).then_some(Device { config })
}

impl Device {
    /// Places a register block in I/O space and lets it answer there.
    pub fn map_io_bar(&self, bar: usize, port: u16) {
        write(self.config + BAR0 + bar * 4, u32::from(port) | 1);
        let command = read(self.config + COMMAND);
        write(self.config + COMMAND, command | u32::from(COMMAND_IO));
    }

    /// Reads a register in the device's configuration space.
    pub fn config_read32(&self, register: usize) -> u32 {
        read(self.config + register)
    }

    /// Writes a register in the device's configuration space. These come in sizes, as some devices
    /// only recognise a register at its own width.
    pub fn config_write32(&self, register: usize, value: u32) {
        write(self.config + register, value);
    }

    /// As [`Device::config_write32`].
    pub fn config_write16(&self, register: usize, value: u16) {
        // SAFETY: as in `write`.
        unsafe { ((self.config + register) as *mut u16).write_volatile(value) }
    }

    /// As [`Device::config_write32`].
    pub fn config_write8(&self, register: usize, value: u8) {
        // SAFETY: as in `write`.
        unsafe { ((self.config + register) as *mut u8).write_volatile(value) }
    }

    /// Places the device's first register block at `address`, and lets it answer there. The
    /// devicetree's PCI memory window is for this: firmware's assignments can't be counted on.
    pub fn map_bar0(&self, address: usize) -> usize {
        let is_64 = read(self.config + BAR0) & BAR_64_BIT != 0;
        write(self.config + BAR0, address as u32);
        if is_64 {
            write(self.config + BAR0 + 4, 0);
        }
        let command = read(self.config + COMMAND);
        write(self.config + COMMAND, command | u32::from(COMMAND_MEMORY));
        address
    }
}
