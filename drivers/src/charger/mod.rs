//! Chargers on I2C, in the terms of the Smart Battery Specification. *model*: see `hermes_kcore::fuel_gauge`.

use crate::bus::{SetOnce, parent_api};
use crate::i2c::{I2cError, I2cRef};
use hermes_kcore::fuel_gauge::{self as sbs, BatteryError};
pub use hermes_kcore::fuel_gauge::Charger;

/// How to find a charger, by its class alone.
pub type ChargerRef = &'static dyn Charger;

pub struct SbsCharger {
    bus: SetOnce<I2cRef>,
    address: u8,
}

impl SbsCharger {
    pub const fn new(address: u8) -> Self {
        Self {
            bus: SetOnce::new(),
            address,
        }
    }

    pub fn start(&self, parent: &str) -> Result<(), i32> {
        self.bus.set(parent_api::<I2cRef>(parent)?);
        Ok(())
    }

    fn bus(&self) -> Result<I2cRef, BatteryError> {
        self.bus.get().copied().ok_or(BatteryError::Bus(I2cError::Device))
    }
}

impl Charger for SbsCharger {
    fn set_charge_current(&self, microamps: u32) -> Result<(), BatteryError> {
        sbs::set_charge_current(self.bus()?, self.address, microamps)
    }

    fn set_charge_voltage(&self, microvolts: u32) -> Result<(), BatteryError> {
        sbs::set_charge_voltage(self.bus()?, self.address, microvolts)
    }

    fn charge_current(&self) -> Result<u32, BatteryError> {
        sbs::charge_current(self.bus()?, self.address)
    }

    fn charge_voltage(&self) -> Result<u32, BatteryError> {
        sbs::charge_voltage(self.bus()?, self.address)
    }

    fn is_online(&self) -> Result<bool, BatteryError> {
        sbs::is_online(self.bus()?, self.address)
    }
}

#[cfg(CONFIG_SBS_CHARGER)]
macro_rules! define_charger {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static CHARGER: SbsCharger = SbsCharger::new(node::REG_ADDR as u8);
            static API: ChargerRef = &CHARGER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CHARGER.start(node::PARENT::PATH)
            }

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PostKernel, init = init, api = &API);
        }
    };
}

#[cfg(CONFIG_SBS_CHARGER)]
hermes_dt::dt_foreach_okay_sbs_sbs_charger!(define_charger);
