//! SPI controllers. What a controller is and how to talk over one are in `hermes_kcore::spi`; what's
//! here opens their registers. A controller's `api` in the device model is a `SpiRef`.

pub use hermes_kcore::spi::{ChipSelect, GpioChipSelect, SpiConfig, SpiController, SpiDevice, SpiError, SpiMode};
pub use hermes_kcore::storage::spi_nor::SpiBus;

#[cfg(CONFIG_SPI_NOR)]
pub mod nor;
#[cfg(CONFIG_SPI_PL022)]
pub mod pl022;
#[cfg(CONFIG_SPI_SIFIVE)]
pub mod sifive;
#[cfg(CONFIG_SPI_SIM)]
pub mod sim;
#[cfg(CONFIG_SPI_SIM_SENSORS)]
pub mod sim_sensors;

/// How to find a controller, by its class alone.
pub type SpiRef = &'static (dyn SpiController + Sync);
