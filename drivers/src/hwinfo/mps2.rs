//! The MPS2 boards' serial communication controller identifies the FPGA image, and the CPU its own
//! design. Neither is different from one such machine to the next, and there's nothing on this board
//! that is, so this says what kind of machine it is, not which one.

use super::{HwInfo, HwInfoError, copy_id};
use crate::shared::Mmio;

const SCC_ID: usize = 0xffc;
const CPUID: Mmio = Mmio(0xe000_ed00);

pub struct Mps2 {
    scc: Mmio,
}

impl Mps2 {
    pub const fn new(address: usize) -> Self {
        Self { scc: Mmio(address) }
    }
}

impl HwInfo for Mps2 {
    fn device_id(&self, out: &mut [u8]) -> Result<usize, HwInfoError> {
        let mut id = [0; 8];
        id[..4].copy_from_slice(&self.scc.read(SCC_ID).to_be_bytes());
        id[4..].copy_from_slice(&CPUID.read(0).to_be_bytes());
        Ok(copy_id(&id, out))
    }
}

macro_rules! define_mps2 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            static INFO: Mps2 = Mps2::new(node::REG_ADDR);
            static API: &'static dyn HwInfo = &INFO;

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_arm_mps2_scc!(define_mps2);
