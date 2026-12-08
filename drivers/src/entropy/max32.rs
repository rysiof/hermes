//! Analog Devices' MAX32 TRNG, `adi,max32-trng`, as Zephyr's `entropy_max32`; what it's told is
//! `hermes_kcore::entropy::max32_trng`'s. Its clock is turned on from its node's `clock-gate`, as the UART's is.

use super::{Entropy, Locked};
use crate::bus::Mmio;
use hermes_kcore::entropy::max32_trng::Max32Trng;

macro_rules! define_max32_trng {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static STATE: Locked<Max32Trng<Mmio>> = Locked::new(Max32Trng::fill);
            static API: &'static dyn Entropy = &STATE;

            fn init(_device: &'static Device) -> Result<(), i32> {
                let [offset, bit] = node::CLOCK_GATE;
                crate::soc::max32::clock_enable(offset, bit);
                STATE.start(Max32Trng::new(Mmio(node::REG_ADDR)))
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

hermes_dt::dt_foreach_okay_adi_max32_trng!(define_max32_trng);
