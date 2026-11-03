//! Xilinx's CANFD controller, as on Versal's low power domain. See `hermes_kcore::can::xcanfd`.

use super::{CanRef, Controller};
use crate::bus::Mmio;
use hermes_kcore::can::xcanfd::{INT_BSOFF, INT_RXFOFLW, INT_RXOK, XcanFd};

pub type Chip = Controller<XcanFd<Mmio>>;

pub const fn new(base: usize, core_clock: u32, rx_depth: u32) -> Chip {
    Controller::new(
        XcanFd::new(Mmio(base), INT_RXOK | INT_RXFOFLW | INT_BSOFF, rx_depth),
        core_clock,
    )
}

macro_rules! define_xlnx_canfd {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static CAN: Chip = new(node::REG_ADDR, node::CLOCK_FREQUENCY, node::RX_FIFO_DEPTH);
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

hermes_dt::dt_foreach_okay_xlnx_canfd_2_0!(define_xlnx_canfd);
