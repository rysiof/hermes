//! Fuel gauges on I2C, in the terms of the Smart Battery Specification. *model*: see `hermes_kcore::fuel_gauge`.

use crate::bus::{SetOnce, parent_api};
use crate::i2c::{I2cError, I2cRef};
use hermes_kcore::fuel_gauge::{BatteryError, GaugeProperty, gauge_property};
pub use hermes_kcore::fuel_gauge::FuelGauge;

/// How to find a gauge, by its class alone.
pub type GaugeRef = &'static dyn FuelGauge;

pub struct SbsGauge {
    bus: SetOnce<I2cRef>,
    address: u8,
}

impl SbsGauge {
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
}

impl FuelGauge for SbsGauge {
    fn get(&self, property: GaugeProperty) -> Result<i64, BatteryError> {
        let bus = *self.bus.get().ok_or(BatteryError::Bus(I2cError::Device))?;
        gauge_property(bus, self.address, property)
    }
}

#[cfg(CONFIG_SBS_GAUGE)]
macro_rules! define_gauge {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static GAUGE: SbsGauge = SbsGauge::new(node::REG_ADDR as u8);
            static API: GaugeRef = &GAUGE;

            fn init(_device: &'static Device) -> Result<(), i32> {
                GAUGE.start(node::PARENT::PATH)
            }

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PostKernel, init = init, api = &API);
        }
    };
}

#[cfg(CONFIG_SBS_GAUGE)]
hermes_dt::dt_foreach_okay_sbs_sbs_gauge!(define_gauge);
