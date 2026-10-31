//! The entropy class: something that gives random bytes, as Zephyr's `entropy_get_entropy`.

use hermes_kcore::device::Device;

#[cfg(CONFIG_ENTROPY_SIM)]
pub mod sim;
#[cfg(CONFIG_VIRTIO_RNG)]
pub mod virtio;

/// Why there are no random bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntropyError {
    /// Another thread is using the device right now. Try again.
    Busy,
    /// The device isn't there, or has gone wrong, and won't be back.
    Failed,
}

/// A source of random bytes, found through its device as `&'static dyn Entropy`, which `of` does.
pub trait Entropy: Sync {
    /// Fills all of `buffer`, or fails. It polls until it's done.
    fn fill(&self, buffer: &mut [u8]) -> Result<(), EntropyError>;
}

/// The entropy source a device provides, if it does.
pub fn of(device: &Device) -> Option<&'static dyn Entropy> {
    device.api::<&'static dyn Entropy>().copied()
}
