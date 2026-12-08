//! Sensors, as a class. What each part does is in `hermes_kcore::sensor`, generic over its bus. This puts
//! one on the bus its devicetree node is under, and keeps it to one request at a time.
//!
//! Parts written over `hermes_kcore::sensor::transport` go through `wired` instead, which puts them on
//! I2C or SPI and wires up their interrupt line, for triggers, which `trigger` gets to a thread.

use crate::bus::{BusLock, SetOnce, parent_api};
use crate::i2c::{I2cError, I2cRef};
use hermes_kcore::sensor::{Attribute, Channel, Sensor, SensorError, SensorPart, SensorValue};

#[cfg(CONFIG_SENSOR_TRIGGER)]
pub mod trigger;
pub mod wired;

/// How to find a sensor, by its class alone.
pub type SensorRef = &'static dyn Sensor;

pub struct Part<P> {
    bus: SetOnce<I2cRef>,
    part: BusLock<P>,
}

impl<P: SensorPart> Part<P> {
    pub const fn new(part: P) -> Self {
        Self {
            bus: SetOnce::new(),
            part: BusLock::new(part),
        }
    }

    /// What it's on, then whether it's what it should be: one that isn't never gets as far as being used.
    pub fn start(&self, parent: &str) -> Result<(), i32> {
        const EIO: i32 = 5;
        self.bus.set(parent_api::<I2cRef>(parent)?);
        self.with(|part, bus| part.init(bus)).map_err(|_| -EIO)
    }

    fn with<R>(&self, f: impl FnOnce(&mut P, I2cRef) -> Result<R, SensorError>) -> Result<R, SensorError> {
        let bus = *self.bus.get().ok_or(SensorError::Bus(I2cError::Device))?;
        let mut part = self.part.lock().ok_or(SensorError::Bus(I2cError::Busy))?;
        f(&mut part, bus)
    }
}

impl<P: SensorPart + Send> Sensor for Part<P> {
    fn fetch(&self) -> Result<(), SensorError> {
        self.with(|part, bus| part.fetch(bus))
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        self.with(|part, _| part.get(channel))
    }

    fn set_attribute(&self, channel: Channel, attribute: Attribute, value: SensorValue) -> Result<(), SensorError> {
        self.with(|part, bus| part.set_attribute(bus, channel, attribute, value))
    }

    fn get_attribute(&self, channel: Channel, attribute: Attribute) -> Result<SensorValue, SensorError> {
        self.with(|part, bus| part.get_attribute(bus, channel, attribute))
    }
}

macro_rules! define_part {
    ($config:meta, $module:ident, $foreach:ident, $kind:ty, |$node_alias:ident| $make:expr) => {
        #[cfg($config)]
        pub mod $module {
            macro_rules! define {
                                ($node:ident) => {
                                    pub mod $node {
                                        use hermes_dt::nodes::$node as $node_alias;
                                        use hermes_kcore::device::Device;

                                        pub static SENSOR: crate::sensor::Part<$kind> = crate::sensor::Part::new($make);
                                        static API: crate::sensor::SensorRef = &SENSOR;

                                        fn init(_device: &'static Device) -> Result<(), i32> {
                                            SENSOR.start($node_alias::PARENT::PATH)
                                        }

                                        hermes_kcore::device_define!(
                                            pub DEVICE,
                                            node = hermes_dt::nodes::$node,
                                            level = PostKernel,
                                            init = init,
                                            api = &API,
                                        );
                                    }
                                };
                            }
            hermes_dt::$foreach!(define);
        }
    };
}

define_part!(
    CONFIG_DPS310,
    dps310,
    dt_foreach_okay_infineon_dps310,
    hermes_kcore::sensor::dps310::Dps310,
    |node| {
        hermes_kcore::sensor::dps310::Dps310::new(node::REG_ADDR as u8, 1000, node::HERMES_UNANSWERED_PRODUCT_ID)
    }
);
define_part!(
    CONFIG_TMP105,
    tmp105,
    dt_foreach_okay_ti_tmp105,
    hermes_kcore::sensor::tmp105::Tmp105,
    |node| { hermes_kcore::sensor::tmp105::Tmp105::new(node::REG_ADDR as u8) }
);
define_part!(
    CONFIG_TMP421,
    tmp421,
    dt_foreach_okay_ti_tmp421,
    hermes_kcore::sensor::tmp421::Tmp421,
    |node| { hermes_kcore::sensor::tmp421::Tmp421::new(node::REG_ADDR as u8, node::DEVICE_ID as u8) }
);
define_part!(
    CONFIG_LSM303DLHC_MAGN,
    lsm303,
    dt_foreach_okay_st_lsm303dlhc_magn,
    hermes_kcore::sensor::lsm303::Lsm303Mag,
    |node| { hermes_kcore::sensor::lsm303::Lsm303Mag::new(node::REG_ADDR as u8) }
);
wired::define_wired!(
    CONFIG_BME280,
    bme280,
    dt_foreach_okay_bosch_bme280,
    hermes_kcore::sensor::bme280::Bme280,
    hermes_kcore::sensor::bme280::Bme280::new()
);
wired::define_wired!(
    CONFIG_LIS3DH,
    lis3dh,
    dt_foreach_okay_st_lis3dh,
    hermes_kcore::sensor::lis3dh::Lis3dh,
    hermes_kcore::sensor::lis3dh::Lis3dh::new()
);
wired::define_wired!(
    CONFIG_LSM6DSO,
    lsm6dso,
    dt_foreach_okay_st_lsm6dso,
    hermes_kcore::sensor::lsm6dso::Lsm6dso,
    hermes_kcore::sensor::lsm6dso::Lsm6dso::new()
);
define_part!(
    CONFIG_SHT3XD,
    sht3x,
    dt_foreach_okay_sensirion_sht3xd,
    hermes_kcore::sensor::sht3x::Sht3x,
    |node| { hermes_kcore::sensor::sht3x::Sht3x::new(node::REG_ADDR as u8) }
);
define_part!(
    CONFIG_INA219,
    ina219,
    dt_foreach_okay_ti_ina219,
    hermes_kcore::sensor::ina219::Ina219,
    |node| {
        hermes_kcore::sensor::ina219::Ina219::new(
            node::REG_ADDR as u8,
            node::CURRENT_LSB_MICROAMPS,
            node::RSHUNT_MICRO_OHMS,
        )
    }
);
