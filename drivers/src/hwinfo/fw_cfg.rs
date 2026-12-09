//! QEMU's firmware configuration device, which among much else holds the machine's `-uuid`: the
//! only thing on these machines that's different from one to another of them. It's reached by the
//! older interface, a selector and a stream of bytes, which needs no DMA, through `QEMU_FWCFG`'s
//! transports and its lock.

use super::{HwInfo, HwInfoError, copy_id};
use crate::firmware::fw_cfg::{self, Port};
use hermes_kcore::fw_cfg::{KEY_SIGNATURE, KEY_UUID, SIGNATURE};

const UUID_SIZE: usize = 16;

/// Finds the ID on any transport. Selecting moves a shared position, so each read has it to itself.
fn read_uuid(port: impl Port) -> Result<[u8; UUID_SIZE], HwInfoError> {
    fw_cfg::with(port, |port| {
        port.select(KEY_SIGNATURE);
        if SIGNATURE.iter().any(|&expected| port.read() != expected) {
            return Err(HwInfoError::NotSupported);
        }
        port.select(KEY_UUID);
        let mut uuid = [0; UUID_SIZE];
        uuid.iter_mut().for_each(|byte| *byte = port.read());
        // What it has if the command line didn't say.
        if uuid == [0; UUID_SIZE] {
            return Err(HwInfoError::NotSet);
        }
        Ok(uuid)
    })
    // Held by someone else, asked from a handler, which can't wait: it can't say now.
    .unwrap_or(Err(HwInfoError::NotSupported))
}

/// In memory, as on Arm and RISC-V.
#[cfg(CONFIG_HWINFO_FW_CFG_MMIO)]
pub struct FwCfgMmio {
    base: usize,
}

#[cfg(CONFIG_HWINFO_FW_CFG_MMIO)]
impl FwCfgMmio {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }
}

#[cfg(CONFIG_HWINFO_FW_CFG_MMIO)]
impl HwInfo for FwCfgMmio {
    fn device_id(&self, out: &mut [u8]) -> Result<usize, HwInfoError> {
        let uuid = read_uuid(fw_cfg::Mmio(self.base))?;
        Ok(copy_id(&uuid, out))
    }
}

/// Through ports, as on a PC.
#[cfg(CONFIG_HWINFO_FW_CFG_IOPORT)]
pub struct FwCfgIoPort {
    port: u16,
}

#[cfg(CONFIG_HWINFO_FW_CFG_IOPORT)]
impl FwCfgIoPort {
    pub const fn new(port: usize) -> Self {
        Self { port: port as u16 }
    }
}

#[cfg(CONFIG_HWINFO_FW_CFG_IOPORT)]
impl HwInfo for FwCfgIoPort {
    fn device_id(&self, out: &mut [u8]) -> Result<usize, HwInfoError> {
        let uuid = read_uuid(fw_cfg::IoPort(self.port))?;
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
