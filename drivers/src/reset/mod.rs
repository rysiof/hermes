//! Reset controllers. What one is and the Zynq's are in `hermes_kcore::reset`.

use crate::bus::{IrqCell, Mmio};
use hermes_kcore::reset::ZynqReset;
pub use hermes_kcore::reset::{ResetController, ResetError};

/// How to find a controller, by its class alone.
pub type ResetRef = &'static dyn ResetController;

pub struct Zynq {
    inner: IrqCell<ZynqReset<Mmio>>,
}

impl Zynq {
    pub const fn new(base: usize) -> Self {
        Self {
            inner: IrqCell::new(ZynqReset::new(Mmio(base))),
        }
    }
}

impl ResetController for Zynq {
    fn assert_line(&self, line: u32) -> Result<(), ResetError> {
        self.inner.with(|reset| reset.assert_line(line))
    }

    fn deassert_line(&self, line: u32) -> Result<(), ResetError> {
        self.inner.with(|reset| reset.deassert_line(line))
    }

    fn status(&self, line: u32) -> Result<bool, ResetError> {
        self.inner.with(|reset| reset.status(line))
    }
}

#[cfg(CONFIG_RESET_ZYNQ)]
macro_rules! define_zynq {
    ($node:ident) => {
        pub mod $node {
            use super::*;

            pub static RESET: Zynq = Zynq::new(hermes_dt::nodes::$node::REG_ADDR);
            static API: ResetRef = &RESET;

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
        }
    };
}

#[cfg(CONFIG_RESET_ZYNQ)]
hermes_dt::dt_foreach_okay_xlnx_zynq_reset!(define_zynq);
