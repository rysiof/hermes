//! Entropy from a virtio random number device, as Zephyr's `entropy_virtio.c`.

use super::{Entropy, EntropyError};
use crate::virtio::{DmaBlock, Memory, Transport, TryLock, find};
use hermes_kcore::virtio::rng::{MEMORY, VirtioRng};
use hermes_kcore::virtio::{DEVICE_RNG, VirtioError};

/// A device, or nothing if it isn't there.
pub struct VirtioEntropy {
    rng: TryLock<Option<VirtioRng<Transport, Memory>>>,
}

impl VirtioEntropy {
    pub const fn new() -> Self {
        Self {
            rng: TryLock::new(None),
        }
    }

    fn start(&self, block: &'static DmaBlock<MEMORY>) -> Result<(), VirtioError> {
        let rng = VirtioRng::new(find(DEVICE_RNG)?, block.memory())?;
        *self.rng.try_lock().ok_or(VirtioError::Full)? = Some(rng);
        Ok(())
    }
}

impl Default for VirtioEntropy {
    fn default() -> Self {
        Self::new()
    }
}

impl Entropy for VirtioEntropy {
    fn fill(&self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        let mut rng = self.rng.try_lock().ok_or(EntropyError::Busy)?;
        let rng = rng.as_mut().ok_or(EntropyError::Failed)?;
        rng.fill(buffer).map_err(|_| EntropyError::Failed)
    }
}

macro_rules! define_virtio_rng {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_kcore::device::Device;

            static BLOCK: DmaBlock<MEMORY> = DmaBlock::new();
            static STATE: VirtioEntropy = VirtioEntropy::new();
            static API: &'static dyn Entropy = &STATE;

            fn init(_device: &'static Device) -> Result<(), i32> {
                STATE.start(&BLOCK).map_err(VirtioError::code)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_virtio_device4!(define_virtio_rng);
