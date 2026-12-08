//! Broadcom's BCM2835 RNG, `brcm,bcm2835-rng`, on the Raspberry Pi 1 to 3, as Zephyr's `entropy_bcm2835_rng`;
//! what it's told is `hermes_kcore::entropy::bcm2835_rng`'s.

use super::{Entropy, Locked};
use crate::bus::Mmio;
use hermes_kcore::entropy::bcm2835_rng::Bcm2835Rng;

macro_rules! define_bcm2835_rng {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_kcore::device::Device;

            static STATE: Locked<Bcm2835Rng<Mmio>> = Locked::new(Bcm2835Rng::fill);
            static API: &'static dyn Entropy = &STATE;

            fn init(_device: &'static Device) -> Result<(), i32> {
                use hermes_dt::nodes::$node as node;
                // RNG_INT_MASK, at 0x10, only if the node's registers reach it.
                STATE.start(Bcm2835Rng::new(Mmio(node::REG_ADDR), node::REG_SIZE > 0x10))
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

hermes_dt::dt_foreach_okay_brcm_bcm2835_rng!(define_bcm2835_rng);
