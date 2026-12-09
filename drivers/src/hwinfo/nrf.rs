//! An nRF's FICR, the factory's own registers, as Zephyr's `hwinfo_nrf` reads them: DEVICEID's two words, at
//! 0x060 and 0x064, which the factory makes different on every part, as eight bytes, the second word first and
//! each most significant byte first, as Zephyr gives them. Why the part last reset is the kernel's, as for every
//! other board here, not RESETREAS's.

use super::{HwInfo, HwInfoError, copy_id};

const DEVICEID0: usize = 0x060;
const DEVICEID1: usize = 0x064;

pub struct Ficr {
    base: usize,
}

impl Ficr {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: the FICR's words, at the address the devicetree gives, only ever read.
        unsafe { ((self.base + offset) as *const u32).read_volatile() }
    }
}

impl HwInfo for Ficr {
    fn device_id(&self, out: &mut [u8]) -> Result<usize, HwInfoError> {
        let mut id = [0; 8];
        id[..4].copy_from_slice(&self.read(DEVICEID1).to_be_bytes());
        id[4..].copy_from_slice(&self.read(DEVICEID0).to_be_bytes());
        Ok(copy_id(&id, out))
    }
}

macro_rules! define_ficr {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            static INFO: Ficr = Ficr::new(node::REG_ADDR);
            static API: &'static dyn HwInfo = &INFO;

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_nordic_nrf_ficr!(define_ficr);
