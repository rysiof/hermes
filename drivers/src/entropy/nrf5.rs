//! Nordic's RNG, `nordic,nrf-rng`, as Zephyr's `entropy_nrf5`; what it's told is `hermes_kcore::entropy::nrf_rng`'s.
//! Polled: Zephyr's keeps pools filled from its interrupt, which an nRF51's 16 KiB can't spare here.

use super::{Entropy, Locked};
use crate::bus::Mmio;
use hermes_kcore::entropy::nrf_rng::NrfRng;

macro_rules! define_nrf_rng {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_kcore::device::Device;

            static STATE: Locked<NrfRng<Mmio>> = Locked::new(NrfRng::fill);
            static API: &'static dyn Entropy = &STATE;

            fn init(_device: &'static Device) -> Result<(), i32> {
                let regs = Mmio(hermes_dt::nodes::$node::REG_ADDR);
                STATE.start(NrfRng::new(regs, cfg!(CONFIG_ENTROPY_NRF5_BIAS_CORRECTION)))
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

hermes_dt::dt_foreach_okay_nordic_nrf_rng!(define_nrf_rng);
