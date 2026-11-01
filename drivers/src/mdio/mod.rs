//! MDIO buses. What one is and the GEM's are in `hermes_kcore::mdio`.

use crate::bus::{BusLock, Mmio};
use hermes_kcore::mdio::GemMdio;
pub use hermes_kcore::mdio::{Mdio, MdioError};

/// How to find a bus, by its class alone.
pub type MdioRef = &'static dyn Mdio;

pub struct Gem {
    inner: BusLock<GemMdio<Mmio>>,
}

impl Gem {
    pub const fn new(base: usize) -> Self {
        Self {
            inner: BusLock::new(GemMdio::new(Mmio(base))),
        }
    }

    pub fn init(&self) -> Result<(), MdioError> {
        self.inner.lock().ok_or(MdioError::Busy)?.init();
        Ok(())
    }
}

impl Mdio for Gem {
    fn read(&self, phy: u8, register: u8) -> Result<u16, MdioError> {
        self.inner.lock().ok_or(MdioError::Busy)?.read(phy, register)
    }

    fn write(&self, phy: u8, register: u8, value: u16) -> Result<(), MdioError> {
        self.inner.lock().ok_or(MdioError::Busy)?.write(phy, register, value)
    }
}

#[cfg(CONFIG_MDIO_GEM)]
macro_rules! define_gem {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_kcore::device::Device;

            pub static MDIO: Gem = Gem::new(hermes_dt::nodes::$node::REG_ADDR);
            static API: MdioRef = &MDIO;

            fn init(_device: &'static Device) -> Result<(), i32> {
                MDIO.init().map_err(|_| -5)
            }

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, init = init, api = &API);
        }
    };
}

#[cfg(CONFIG_MDIO_GEM)]
hermes_dt::dt_foreach_okay_cdns_gem_mdio!(define_gem);
