//! TPMs, as a class: Zephyr has none, nor a driver for any TPM, so the shape is this tree's. What a TPM 2.0
//! is told is `hermes_kcore::tpm`'s; a driver here is a transport for it and the device that owns one.

use hermes_kcore::device::Device;
pub use hermes_kcore::tpm::tis::Identity;
pub use hermes_kcore::tpm::{PCRS, SHA256_SIZE, TpmError};

#[cfg(CONFIG_TPM_TIS)]
pub mod tis;

/// A TPM 2.0, found through its device as `&'static dyn Tpm`, which `of` does. One command at a time: a
/// thread that finds it in use waits its turn. An interrupt handler is told it's busy whether or not it is, as
/// a command takes a TPM from milliseconds to seconds, all of it spent waiting.
pub trait Tpm: Sync {
    /// What its interface says it is.
    fn identity(&self) -> Result<Identity, TpmError>;
    /// Whether something that ran before, a PC's firmware for one, had already sent it the Startup, and so may
    /// have measured things into its PCRs. False if its device's `init` did it, or it never started.
    fn started_by_firmware(&self) -> bool;
    /// The manufacturer's four characters.
    fn manufacturer(&self) -> Result<[u8; 4], TpmError>;
    /// Fills all of `buffer` with the TPM's random bytes.
    fn get_random(&self, buffer: &mut [u8]) -> Result<(), TpmError>;
    /// Extends a PCR's SHA-256 bank with a digest.
    fn pcr_extend(&self, pcr: u32, digest: &[u8; SHA256_SIZE]) -> Result<(), TpmError>;
    /// Reads a PCR's SHA-256 bank.
    fn pcr_read(&self, pcr: u32) -> Result<[u8; SHA256_SIZE], TpmError>;
    /// TPM2_Shutdown, saving its state for a Startup of saved state if `saved_state`. Its device's `init`
    /// did the Startup, if nothing had before.
    fn shutdown(&self, saved_state: bool) -> Result<(), TpmError>;
}

pub type TpmRef = &'static dyn Tpm;

/// The TPM a device provides, if it does.
pub fn of(device: &Device) -> Option<TpmRef> {
    device.api::<TpmRef>().copied()
}

/// A failure as a device's `init` reports it.
pub fn errno(error: TpmError) -> i32 {
    const EIO: i32 = 5;
    const EBUSY: i32 = 16;
    const ENODEV: i32 = 19;
    const EINVAL: i32 = 22;
    const ETIMEDOUT: i32 = 116;
    -match error {
        TpmError::Busy => EBUSY,
        TpmError::Timeout => ETIMEDOUT,
        TpmError::NoDevice => ENODEV,
        TpmError::NoSuchPcr => EINVAL,
        _ => EIO,
    }
}
