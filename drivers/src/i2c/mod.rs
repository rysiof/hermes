//! I2C controllers. What a bus is and how to talk over one are in `hermes_kcore::i2c`; what's here
//! opens their registers. A bus's `api` in the device model is an `I2cRef`.

pub use hermes_kcore::i2c::{I2cBus, I2cError, I2cMsg};

#[cfg(CONFIG_I2C_BCM2711)]
pub mod bcm2711;
#[cfg(CONFIG_I2C_ICH9)]
pub mod ich9;
#[cfg(CONFIG_I2C_SIM)]
pub mod sim;
#[cfg(CONFIG_I2C_SIM_SENSORS)]
pub mod sim_sensors;
#[cfg(CONFIG_I2C_TCA954X)]
pub mod tca954x;
#[cfg(CONFIG_I2C_VERSATILE)]
pub mod versatile;

/// How to find a bus, by its class alone.
pub type I2cRef = &'static (dyn I2cBus + Sync);
