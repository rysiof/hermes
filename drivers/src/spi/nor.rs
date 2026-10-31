//! A SPI NOR chip, as a devicetree node on some controller. The protocol is in
//! `hermes_kcore::storage::spi_nor`. A chip isn't opened until it's asked for, as in `hermes::storage`.

use crate::bus::{SetOnce, parent_api};
use crate::spi::SpiRef;
use hermes_kcore::spi::{ChipSelect, SpiConfig, SpiDevice};

pub struct Nor {
    controller: SetOnce<SpiRef>,
    config: SpiConfig,
    size_in_bits: u32,
}

impl Nor {
    pub const fn new(frequency: u32, size_in_bits: u32) -> Self {
        Self {
            controller: SetOnce::new(),
            config: SpiConfig::new(frequency),
            size_in_bits,
        }
    }

    /// Finds the controller, which has started first, as its node's parent.
    pub fn start(&self, parent: &str) -> Result<(), i32> {
        self.controller.set(parent_api::<SpiRef>(parent)?);
        Ok(())
    }

    /// How big the devicetree says it is, for if the chip doesn't.
    pub fn size(&self) -> usize {
        self.size_in_bits as usize / 8
    }

    /// The chip, as something to run transactions on. `cs` is for where nothing else moves its chip
    /// select.
    pub fn device(&self, cs: Option<&'static (dyn ChipSelect + Sync)>) -> Option<SpiDevice<'static>> {
        Some(SpiDevice {
            controller: *self.controller.get()?,
            config: self.config,
            cs,
        })
    }
}

macro_rules! define_nor {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static NOR: Nor = Nor::new(node::SPI_MAX_FREQUENCY, node::SIZE);

            fn init(_device: &'static Device) -> Result<(), i32> {
                NOR.start(node::PARENT::PATH)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                api = &NOR,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_jedec_spi_nor!(define_nor);
