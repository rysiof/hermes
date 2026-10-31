//! QEMU's firmware configuration device, which among much else holds the machine's `-uuid`: the
//! only thing on these machines that's different from one to another of them. It's reached by the
//! older interface, a selector and a stream of bytes, which needs no DMA.

use super::{HwInfo, HwInfoError, copy_id};
use crate::shared::IrqCell;

const SELECT_SIGNATURE: u16 = 0x00;
const SELECT_UUID: u16 = 0x02;
const SIGNATURE: [u8; 4] = *b"QEMU";
const UUID_SIZE: usize = 16;

/// Finds the ID on any transport. Selecting moves a shared position, so each read has it to itself.
fn read_uuid(
    lock: &IrqCell<()>,
    select: impl Fn(u16),
    next_byte: impl Fn() -> u8,
) -> Result<[u8; UUID_SIZE], HwInfoError> {
    lock.with(|_| {
        select(SELECT_SIGNATURE);
        if SIGNATURE.iter().any(|&expected| next_byte() != expected) {
            return Err(HwInfoError::NotSupported);
        }
        select(SELECT_UUID);
        let mut uuid = [0; UUID_SIZE];
        uuid.iter_mut().for_each(|byte| *byte = next_byte());
        // What it has if the command line didn't say.
        if uuid == [0; UUID_SIZE] {
            return Err(HwInfoError::NotSet);
        }
        Ok(uuid)
    })
}

/// In memory, as on Arm and RISC-V. The selector is big-endian, whatever the CPU.
#[cfg(CONFIG_HWINFO_FW_CFG_MMIO)]
pub struct FwCfgMmio {
    base: usize,
    lock: IrqCell<()>,
}

#[cfg(CONFIG_HWINFO_FW_CFG_MMIO)]
impl FwCfgMmio {
    const DATA: usize = 0;
    const SELECTOR: usize = 8;

    pub const fn new(base: usize) -> Self {
        Self {
            base,
            lock: IrqCell::new(()),
        }
    }
}

#[cfg(CONFIG_HWINFO_FW_CFG_MMIO)]
impl HwInfo for FwCfgMmio {
    fn device_id(&self, out: &mut [u8]) -> Result<usize, HwInfoError> {
        let uuid = read_uuid(
            &self.lock,
            // SAFETY: this device's registers, at the address the devicetree gives.
            |key| unsafe { ((self.base + Self::SELECTOR) as *mut u16).write_volatile(key.to_be()) },
            // SAFETY: as above.
            || unsafe { ((self.base + Self::DATA) as *const u8).read_volatile() },
        )?;
        Ok(copy_id(&uuid, out))
    }
}

/// Through ports, as on a PC.
#[cfg(CONFIG_HWINFO_FW_CFG_IOPORT)]
pub struct FwCfgIoPort {
    port: u16,
    lock: IrqCell<()>,
}

#[cfg(CONFIG_HWINFO_FW_CFG_IOPORT)]
impl FwCfgIoPort {
    pub const fn new(port: usize) -> Self {
        Self {
            port: port as u16,
            lock: IrqCell::new(()),
        }
    }
}

#[cfg(CONFIG_HWINFO_FW_CFG_IOPORT)]
impl HwInfo for FwCfgIoPort {
    fn device_id(&self, out: &mut [u8]) -> Result<usize, HwInfoError> {
        use crate::shared::port::{read8, write16};
        let uuid = read_uuid(&self.lock, |key| write16(self.port, key), || read8(self.port + 1))?;
        Ok(copy_id(&uuid, out))
    }
}

#[cfg(CONFIG_HWINFO_FW_CFG_MMIO)]
macro_rules! define_fw_cfg_mmio {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            static INFO: FwCfgMmio = FwCfgMmio::new(node::REG_ADDR);
            static API: &'static dyn HwInfo = &INFO;

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

#[cfg(CONFIG_HWINFO_FW_CFG_MMIO)]
hermes_dt::dt_foreach_okay_qemu_fw_cfg_mmio!(define_fw_cfg_mmio);

#[cfg(CONFIG_HWINFO_FW_CFG_IOPORT)]
macro_rules! define_fw_cfg_ioport {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            static INFO: FwCfgIoPort = FwCfgIoPort::new(node::REG_ADDR);
            static API: &'static dyn HwInfo = &INFO;

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

#[cfg(CONFIG_HWINFO_FW_CFG_IOPORT)]
hermes_dt::dt_foreach_okay_qemu_fw_cfg_ioport!(define_fw_cfg_ioport);
