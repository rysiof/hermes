//! An I2C bus in software only, with models of sensors from `hermes_kcore::sensor::emul` on the end of its
//! wires, as Zephyr's sensor emulators are on its emulated bus. What's tested on this hasn't met a real
//! part, so it's *model*, in the terms of `docs/ZEPHYR_PORT.md`.

use crate::bus::BusLock;
use hermes_kcore::i2c::bitbang::BitBang;
use hermes_kcore::i2c::sim::WireBus;
use hermes_kcore::i2c::{I2cBus, I2cError, I2cMsg};
use hermes_kcore::sensor::emul::Parts;

pub struct Bus {
    inner: BusLock<BitBang<WireBus<Parts>>>,
}

impl Bus {
    pub const fn new() -> Self {
        Self {
            inner: BusLock::new(BitBang::new(WireBus::new(Parts::new()))),
        }
    }

    /// A look at the models, for what the world outside does to them.
    pub fn with_parts<R>(&self, f: impl FnOnce(&mut Parts) -> R) -> Result<R, I2cError> {
        let mut guard = self.inner.lock().ok_or(I2cError::Busy)?;
        Ok(f(guard.lines().target()))
    }

    /// How many times what's above has broken the bus's rules.
    pub fn violations(&self) -> Result<u32, I2cError> {
        let mut guard = self.inner.lock().ok_or(I2cError::Busy)?;
        Ok(guard.lines().violations())
    }
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

impl I2cBus for Bus {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        self.inner.lock().ok_or(I2cError::Busy)?.transfer(address, messages)
    }
}

macro_rules! define_sim_sensors {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::i2c::I2cRef;

            pub static BUS: Bus = Bus::new();
            static API: I2cRef = &BUS;

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_sim_sensor_i2c!(define_sim_sensors);
