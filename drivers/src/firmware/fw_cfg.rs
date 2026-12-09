//! QEMU's firmware configuration device, Zephyr's `QEMU_FWCFG`: the two ways of reaching it, and the one lock
//! that whoever uses it takes, as selecting moves a position the device keeps for everyone. What's done with it
//! is `hermes_kcore::fw_cfg`'s: the machine's ID for hwinfo, and ramfb's settings.
//!
//! A machine has one, so there's one lock for any of them. No interrupt handler uses the device, so the lock
//! leaves interrupts alone: a directory read a byte at a time is long to hold them off for.

use crate::bus::BusLock;
pub use hermes_kcore::fw_cfg::{FwCfgError, Port};

static LOCK: BusLock<()> = BusLock::new(());

/// Has the device to itself while `f` runs, waiting for whoever has it; `Busy` only to a caller that can't wait.
pub fn with<P: Port, R>(mut port: P, f: impl FnOnce(&mut P) -> R) -> Result<R, FwCfgError> {
    let _held = LOCK.lock().ok_or(FwCfgError::Busy)?;
    Ok(f(&mut port))
}

/// In memory, as on Arm and RISC-V: the data register, the selector at 8, big-endian whatever the CPU, and the
/// DMA address at 16, big-endian, its low half last, which starts the transfer.
#[cfg(CONFIG_QEMU_FWCFG_MMIO)]
pub struct Mmio(pub usize);

#[cfg(CONFIG_QEMU_FWCFG_MMIO)]
impl Mmio {
    const DATA: usize = 0;
    const SELECTOR: usize = 8;
    const DMA: usize = 16;
}

#[cfg(CONFIG_QEMU_FWCFG_MMIO)]
impl Port for Mmio {
    fn select(&mut self, key: u16) {
        // SAFETY: this device's registers, at the address the devicetree gives.
        unsafe { ((self.0 + Self::SELECTOR) as *mut u16).write_volatile(key.to_be()) }
    }

    fn read(&mut self) -> u8 {
        // SAFETY: as in `select`.
        unsafe { ((self.0 + Self::DATA) as *const u8).read_volatile() }
    }

    fn dma(&mut self, descriptor: u64) {
        // SAFETY: as in `select`; the node's 0x18 bytes reach the DMA register.
        unsafe {
            ((self.0 + Self::DMA) as *mut u32).write_volatile(((descriptor >> 32) as u32).to_be());
            ((self.0 + Self::DMA + 4) as *mut u32).write_volatile((descriptor as u32).to_be());
        }
    }
}

/// Through ports, as on a PC: the selector, the data port after it, and the DMA address at 4 and 8 from it,
/// big-endian, its low half last.
#[cfg(CONFIG_QEMU_FWCFG_IOPORT)]
pub struct IoPort(pub u16);

#[cfg(CONFIG_QEMU_FWCFG_IOPORT)]
impl Port for IoPort {
    fn select(&mut self, key: u16) {
        crate::shared::port::write16(self.0, key);
    }

    fn read(&mut self) -> u8 {
        crate::shared::port::read8(self.0 + 1)
    }

    fn dma(&mut self, descriptor: u64) {
        crate::shared::port::write32(self.0 + 4, ((descriptor >> 32) as u32).to_be());
        crate::shared::port::write32(self.0 + 8, (descriptor as u32).to_be());
    }
}
