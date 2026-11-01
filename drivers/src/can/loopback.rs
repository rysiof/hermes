//! A controller with no bus at all, as Zephyr's `can_loopback`, on any board. See `hermes_kcore::can::loopback`.

use super::{CanRef, Controller};
use hermes_kcore::can::loopback::Loopback;

/// Timing has to come to something, though nothing times anything here.
const CORE_CLOCK: u32 = 16_000_000;

pub type Chip = Controller<Loopback>;

pub const fn new() -> Chip {
    Controller::new(Loopback::new(), CORE_CLOCK)
}

macro_rules! define_loopback {
    ($node:ident) => {
        pub mod $node {
            use super::*;

            pub static CAN: Chip = new();
            static API: CanRef = &CAN;

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_zephyr_can_loopback!(define_loopback);
