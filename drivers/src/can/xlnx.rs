//! Xilinx's CAN controller on the ZynqMP's peripheral bus. See `hermes_kcore::can::xcan`.

use super::{CanRef, Controller};
use crate::bus::Mmio;
use hermes_kcore::can::xcan::{INT_BSOFF, INT_RXNEMP, Xcan};

pub type Chip = Controller<Xcan<Mmio>>;

pub const fn new(base: usize, core_clock: u32) -> Chip {
    Controller::new(Xcan::new(Mmio(base), INT_RXNEMP | INT_BSOFF), core_clock)
}

macro_rules! define_xlnx {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static CAN: Chip = new(node::REG_ADDR, node::CLOCK_FREQUENCY);
            static API: CanRef = &CAN;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CAN.init().map_err(|_| -5)
            }

            pub fn on_interrupt() {
                CAN.drain();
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

hermes_dt::dt_foreach_okay_xlnx_zynqmp_can_1_0!(define_xlnx);
