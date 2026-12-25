//! A TPM's random number generator as an entropy source: TPM2_GetRandom, through the TPM the node's under.
//! Zephyr has no such source, having no TPM. A TPM in the middle of another command makes a thread wait its
//! turn. An interrupt handler's always told it's busy: a command's waited for by spinning, for as long as
//! `TPM_TIS_TIMEOUT_MS` at each step of it.

use super::{Entropy, EntropyError};
use crate::tpm::{TpmError, TpmRef};

pub struct TpmEntropy {
    tpm: crate::bus::SetOnce<TpmRef>,
}

impl TpmEntropy {
    pub const fn new() -> Self {
        Self {
            tpm: crate::bus::SetOnce::new(),
        }
    }
}

impl Default for TpmEntropy {
    fn default() -> Self {
        Self::new()
    }
}

impl Entropy for TpmEntropy {
    fn fill(&self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        let tpm = self.tpm.get().ok_or(EntropyError::Failed)?;
        tpm.get_random(buffer).map_err(|error| match error {
            TpmError::Busy => EntropyError::Busy,
            _ => EntropyError::Failed,
        })
    }
}

macro_rules! define_tpm_entropy {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_kcore::device::Device;

            static SOURCE: TpmEntropy = TpmEntropy::new();
            static API: &'static dyn Entropy = &SOURCE;

            fn init(_device: &'static Device) -> Result<(), i32> {
                SOURCE
                    .tpm
                    .set(crate::bus::parent_api::<TpmRef>(hermes_dt::nodes::$node::PARENT::PATH)?);
                Ok(())
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PostKernel,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_tpm_entropy!(define_tpm_entropy);
