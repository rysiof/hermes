//! The simulator is whatever its devicetree says it is.

use super::{HwInfo, HwInfoError, copy_id};

pub struct SimHwInfo {
    id: u32,
}

impl SimHwInfo {
    pub const fn new(id: u32) -> Self {
        Self { id }
    }
}

impl HwInfo for SimHwInfo {
    fn device_id(&self, out: &mut [u8]) -> Result<usize, HwInfoError> {
        Ok(copy_id(&self.id.to_be_bytes(), out))
    }
}

macro_rules! define_sim_hwinfo {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            static INFO: SimHwInfo = SimHwInfo::new(node::DEVICE_ID);
            static API: &'static dyn HwInfo = &INFO;

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_sim_hwinfo!(define_sim_hwinfo);
