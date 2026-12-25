//! The entropy class: something that gives random bytes, as Zephyr's `entropy_get_entropy`.

use hermes_kcore::device::Device;

#[cfg(all(CONFIG_ENTROPY_ARM64_RNG, target_arch = "aarch64"))]
pub mod arm64_rng;
#[cfg(CONFIG_ENTROPY_BRCM_BCM2835_RNG)]
pub mod bcm2835;
#[cfg(CONFIG_ENTROPY_MAX32_TRNG)]
pub mod max32;
#[cfg(CONFIG_ENTROPY_NRF5_RNG)]
pub mod nrf5;
#[cfg(all(CONFIG_ENTROPY_RISCV_ZKR, any(target_arch = "riscv32", target_arch = "riscv64")))]
pub mod riscv_zkr;
#[cfg(CONFIG_ENTROPY_SIM)]
pub mod sim;
#[cfg(CONFIG_ENTROPY_TPM)]
pub mod tpm;
#[cfg(CONFIG_VIRTIO_RNG)]
pub mod virtio;

pub use hermes_kcore::entropy::EntropyError;

/// A source of random bytes, found through its device as `&'static dyn Entropy`, which `of` does.
pub trait Entropy: Sync {
    /// Fills all of `buffer`, or fails. It polls until it's done.
    fn fill(&self, buffer: &mut [u8]) -> Result<(), EntropyError>;
}

/// The entropy source a device provides, if it does.
pub fn of(device: &Device) -> Option<&'static dyn Entropy> {
    device.api::<&'static dyn Entropy>().copied()
}

/// A generator behind registers, which one thread at a time can be filling from: another that finds it in use is
/// told it's busy, as with virtio's.
#[cfg(any(CONFIG_ENTROPY_BRCM_BCM2835_RNG, CONFIG_ENTROPY_MAX32_TRNG, CONFIG_ENTROPY_NRF5_RNG))]
pub struct Locked<T> {
    inner: crate::bus::TryLock<Option<T>>,
    fill: fn(&mut T, &mut [u8]) -> Result<(), EntropyError>,
}

#[cfg(any(CONFIG_ENTROPY_BRCM_BCM2835_RNG, CONFIG_ENTROPY_MAX32_TRNG, CONFIG_ENTROPY_NRF5_RNG))]
impl<T> Locked<T> {
    pub const fn new(fill: fn(&mut T, &mut [u8]) -> Result<(), EntropyError>) -> Self {
        Self {
            inner: crate::bus::TryLock::new(None),
            fill,
        }
    }

    /// Takes the generator, set up, from its device's init.
    pub fn start(&self, generator: T) -> Result<(), i32> {
        const EBUSY: i32 = 16;
        *self.inner.try_lock().ok_or(-EBUSY)? = Some(generator);
        Ok(())
    }
}

#[cfg(any(CONFIG_ENTROPY_BRCM_BCM2835_RNG, CONFIG_ENTROPY_MAX32_TRNG, CONFIG_ENTROPY_NRF5_RNG))]
impl<T: Send> Entropy for Locked<T> {
    fn fill(&self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        let mut inner = self.inner.try_lock().ok_or(EntropyError::Busy)?;
        let generator = inner.as_mut().ok_or(EntropyError::Failed)?;
        (self.fill)(generator, buffer)
    }
}
