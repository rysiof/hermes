//! Telling this machine from others, as Zephyr's `hwinfo` class does. Why it last reset comes from
//! the kernel, as `hermes::hwinfo::reset_cause`, as that's in retained RAM rather than in hardware.

/// Why a machine can't say who it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HwInfoError {
    /// Nothing on this board can.
    NotSupported,
    /// It could, but nobody has told it: a QEMU run with no `-uuid`.
    NotSet,
}

/// Where a device ID comes from. A device of this class has `&'static dyn HwInfo` as its `api`.
pub trait HwInfo: Sync {
    /// Copies in as much of the ID as fits, and returns how many bytes that is.
    fn device_id(&self, out: &mut [u8]) -> Result<usize, HwInfoError>;
}

/// Puts as much of `id` in `out` as fits.
pub fn copy_id(id: &[u8], out: &mut [u8]) -> usize {
    let length = id.len().min(out.len());
    out[..length].copy_from_slice(&id[..length]);
    length
}

#[cfg(any(CONFIG_HWINFO_FW_CFG_MMIO, CONFIG_HWINFO_FW_CFG_IOPORT))]
pub mod fw_cfg;
#[cfg(CONFIG_HWINFO_MPS2)]
pub mod mps2;
#[cfg(CONFIG_HWINFO_NRF)]
pub mod nrf;
#[cfg(CONFIG_HWINFO_SIM)]
pub mod sim;
