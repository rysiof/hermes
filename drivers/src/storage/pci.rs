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
#[cfg(any(CONFIG_VIRTIO_PCI, CONFIG_UHC_XHCI))]
const COMMAND_BUS_MASTER: u16 = 1 << 2;
#[cfg(any(CONFIG_VIRTIO_PCI, CONFIG_UHC_XHCI))]
const BAR_IO: u32 = 0b1;
#[cfg(any(CONFIG_VIRTIO_PCI, CONFIG_UHC_XHCI))]
const BAR_ADDRESS_MASK: u32 = !0xf;
#[cfg(any(CONFIG_VIRTIO_PCI, CONFIG_UHC_XHCI))]
const SUBSYSTEM_ID: usize = 0x2c;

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

/// Every device on bus 0 at function 0, in slot order.
#[cfg(CONFIG_VIRTIO_PCI)]
pub fn devices() -> impl Iterator<Item = (usize, Device)> {
    (0..SLOTS).filter_map(|slot| {
        let device = Device {
            config: ECAM + slot * SLOT_SPACE,
        };
        (read(device.config + ID) as u16 != u16::MAX).then_some((slot, device))
    })
}

#[cfg(any(CONFIG_VIRTIO_PCI, CONFIG_UHC_XHCI))]
impl Device {
    /// The vendor, and the device.
    pub fn id(&self) -> (u16, u16) {
        let id = read(self.config + ID);
        (id as u16, (id >> 16) as u16)
    }

    /// The device part of the subsystem ID.
    pub fn subsystem_device(&self) -> u16 {
        (read(self.config + SUBSYSTEM_ID) >> 16) as u16
    }

    pub fn read8(&self, offset: usize) -> u8 {
        (read(self.config + (offset & !3)) >> (8 * (offset & 3))) as u8
    }

    pub fn read32(&self, offset: usize) -> u32 {
        read(self.config + offset)
    }

    /// Places a memory region at `address`, and lets the device answer there and reach memory
    /// itself. Returns the region's size. `None` means there's no such region, or it's for I/O
    /// ports, and the device is left with its memory decoding off.
    pub fn map_bar(&self, index: u8, address: usize) -> Option<u64> {
        let bar = self.config + BAR0 + 4 * usize::from(index);
        let command = read(self.config + COMMAND);
        write(self.config + COMMAND, command & !u32::from(COMMAND_MEMORY));
        let original = read(bar);
        if original & BAR_IO != 0 {
            return None;
        }
        // A region's size shows in which address bits it lets be written.
        write(bar, u32::MAX);
        let low = read(bar) & BAR_ADDRESS_MASK;
        let size = if original & BAR_64_BIT != 0 {
            write(bar + 4, u32::MAX);
            let high = read(bar + 4);
            !(u64::from(high) << 32 | u64::from(low)) + 1
        } else {
            u64::from(!low) + 1
        };
        if low == 0 && original & BAR_64_BIT == 0 {
            return None;
        }
        write(bar, address as u32);
        if original & BAR_64_BIT != 0 {
            write(bar + 4, 0);
        }
        write(
            self.config + COMMAND,
            command | u32::from(COMMAND_MEMORY) | u32::from(COMMAND_BUS_MASTER),
        );
        Some(size)
    }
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
