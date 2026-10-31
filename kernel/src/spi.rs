//! SPI controllers, as Zephyr's: find one by its devicetree label, and use it through `SpiController`,
//! or make a `SpiDevice` of it for one peripheral. SPI NOR chips are found with `nor`.
//!
//! ```ignore
//! let spi = hermes::spi::get("spi0").unwrap();
//! let mut id = [0; 3];
//! spi.transfer(&SpiConfig::new(1_000_000), Some(&MY_CS), &[0x9f], &[], &mut id)?;
//! ```

use hermes_drivers::spi::SpiRef;
pub use hermes_kcore::spi::{ChipSelect, GpioChipSelect, SpiConfig, SpiController, SpiDevice, SpiError, SpiMode};
#[cfg(CONFIG_SPI_NOR)]
pub use hermes_kcore::storage::spi_nor::{SpiBus, SpiNor};

/// The controller with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<SpiRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<SpiRef>().copied())?
}

/// Opens the SPI NOR chip with this devicetree label or path, finding out what it is on the way. `cs`
/// is what moves its chip select, if the controller doesn't have one of its own to.
#[cfg(CONFIG_SPI_NOR)]
pub fn nor(
    name: &str,
    cs: Option<&'static (dyn ChipSelect + Sync)>,
) -> Result<SpiNor<SpiDevice<'static>>, hermes_kcore::storage::StorageError> {
    use hermes_kcore::storage::StorageError;
    let device = crate::device::get(name).ok_or(StorageError::NoDevice)?;
    let chip = device
        .api::<hermes_drivers::spi::nor::Nor>()
        .ok_or(StorageError::NoDevice)?;
    let bus = chip.device(cs).ok_or(StorageError::NoDevice)?;
    SpiNor::new(bus, chip.size())
}

#[cfg(CONFIG_SPI_PL022)]
macro_rules! connect_pl022 {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::spi::pl022::$node::interrupt,
            0
        );
    };
}

// Shared, as on MPS2 two of these are behind each of its lines.
#[cfg(CONFIG_SPI_PL022)]
hermes_dt::dt_foreach_okay_arm_pl022!(connect_pl022);
