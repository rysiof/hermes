//! Device drivers. Each is compiled only if Kconfig enables it, which by default
//! follows whether the devicetree has an enabled node for it.
//!
//! Drivers sit below the kernel and know nothing about it; the kernel wires them
//! up, because it needs them (console, timer, interrupt controller) to run at all.
#![no_std]

pub mod bus;
#[cfg(CONFIG_EEPROM)]
pub mod eeprom;
#[cfg(CONFIG_GPIO)]
pub mod gpio;
#[cfg(CONFIG_I2C)]
pub mod i2c;
pub mod intc;
pub mod memprot;
pub mod power_domain;
pub mod serial;
#[cfg(CONFIG_SPI)]
pub mod spi;
pub mod storage;
pub mod timer;
