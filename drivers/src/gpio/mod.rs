//! GPIO ports. What a port is and its decisions are in `hermes_kcore::gpio`; what's here opens their
//! registers. A port's `api` in the device model is a `GpioRef`.

pub use hermes_kcore::gpio::{CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt, Pull};

#[cfg(CONFIG_GPIO_BCM2711)]
pub mod bcm2711;
#[cfg(CONFIG_GPIO_MPS2_FPGAIO)]
pub mod mps2_fpgaio;
#[cfg(CONFIG_GPIO_NRFX)]
pub mod nrf;
#[cfg(CONFIG_GPIO_PCA_SERIES)]
pub mod pca95xx;
#[cfg(CONFIG_GPIO_PL061)]
pub mod pl061;
#[cfg(CONFIG_GPIO_SIFIVE)]
pub mod sifive;
#[cfg(CONFIG_GPIO_SIM)]
pub mod sim;
#[cfg(CONFIG_GPIO_STM32)]
pub mod stm32;

/// How to find a port, by its class alone.
pub type GpioRef = &'static (dyn GpioPort + Sync);
