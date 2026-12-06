//! An SD card on an SPI controller, `zephyr,sdhc-spi-slot`, as Zephyr's `sdhc_spi`. The card's protocol is
//! `hermes_kcore::storage::sd_spi`'s; what's here finds the controller, as the node's parent, and moves
//! bytes through it with the card held selected on the controller's own chip select.

use crate::bus::{SetOnce, parent_api};
use crate::spi::SpiRef;
use hermes_kcore::spi::SpiConfig;
use hermes_kcore::storage::StorageError;
use hermes_kcore::storage::sd_spi::SdSpiBus;

pub struct Slot {
    controller: SetOnce<SpiRef>,
    line: u8,
    max_frequency: u32,
}

impl Slot {
    pub const fn new(line: u8, max_frequency: u32) -> Self {
        Self {
            controller: SetOnce::new(),
            line,
            max_frequency,
        }
    }

    pub fn start(&self, parent: &str) -> Result<(), i32> {
        self.controller.set(parent_api::<SpiRef>(parent)?);
        Ok(())
    }

    /// The slot, as a bus to a card, at the slowest clock until it's told otherwise.
    pub fn bus(&'static self) -> Result<SlotBus, StorageError> {
        Ok(SlotBus {
            controller: *self.controller.get().ok_or(StorageError::NoDevice)?,
            line: self.line,
            config: SpiConfig::new(self.max_frequency.min(400_000)),
            max_frequency: self.max_frequency,
        })
    }
}

/// A slot's card, through its controller.
pub struct SlotBus {
    controller: SpiRef,
    line: u8,
    config: SpiConfig,
    max_frequency: u32,
}

impl SdSpiBus for SlotBus {
    fn select(&mut self, selected: bool) -> Result<(), StorageError> {
        Ok(self.controller.hold_cs(self.line, selected)?)
    }

    fn exchange(&mut self, data: &mut [u8]) -> Result<(), StorageError> {
        let mut tx = [0u8; 64];
        for piece in data.chunks_mut(tx.len()) {
            tx[..piece.len()].copy_from_slice(piece);
            self.controller
                .transceive(&self.config, None, &tx[..piece.len()], piece)?;
        }
        Ok(())
    }

    fn set_clock(&mut self, hz: u32) -> Result<(), StorageError> {
        self.config = SpiConfig::new(hz.min(self.max_frequency));
        Ok(())
    }
}

macro_rules! define_slot {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static SLOT: Slot = Slot::new(node::REG_ADDR as u8, node::SPI_MAX_FREQUENCY);

            fn init(_device: &'static Device) -> Result<(), i32> {
                SLOT.start(node::PARENT::PATH)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PostKernel,
                init = init,
                api = &SLOT,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_zephyr_sdhc_spi_slot!(define_slot);

/// The devicetree's first slot.
pub fn first() -> Option<&'static Slot> {
    let mut found = None;
    macro_rules! try_node {
        ($node:ident) => {
            if found.is_none() {
                found = Some(&$node::SLOT);
            }
        };
    }
    hermes_dt::dt_foreach_okay_zephyr_sdhc_spi_slot!(try_node);
    found
}
