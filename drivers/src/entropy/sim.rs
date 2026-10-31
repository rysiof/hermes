//! Simulated entropy, for `native_sim`. **It is not cryptographic in any way:** the same sequence
//! comes out on every run, as anything else would stop a failure under the simulator from being
//! replayed. It's SplitMix64, whose whole state is a counter, which suits an atomic.

use super::{Entropy, EntropyError};
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;

/// A generator with nothing behind it.
pub struct SimEntropy {
    state: AtomicU64,
}

impl SimEntropy {
    pub const fn new() -> Self {
        Self {
            state: AtomicU64::new(0x4845_524d_4553_0001),
        }
    }

    fn next(&self) -> u64 {
        let mut z = self.state.fetch_add(GAMMA, Relaxed).wrapping_add(GAMMA);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

impl Default for SimEntropy {
    fn default() -> Self {
        Self::new()
    }
}

impl Entropy for SimEntropy {
    fn fill(&self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        for chunk in buffer.chunks_mut(8) {
            chunk.copy_from_slice(&self.next().to_le_bytes()[..chunk.len()]);
        }
        Ok(())
    }
}

macro_rules! define_sim_entropy {
    ($node:ident) => {
        pub mod $node {
            use super::*;

            static STATE: SimEntropy = SimEntropy::new();
            static API: &'static dyn Entropy = &STATE;

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_sim_entropy!(define_sim_entropy);
