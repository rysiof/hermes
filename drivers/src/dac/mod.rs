//! Digital to analog converters. QEMU has none that does anything, so only Zephyr's `dac_emul` is here.

pub use hermes_kcore::dac::{Dac, DacError};

/// How to find a DAC, by its class alone.
pub type DacRef = &'static dyn Dac;

#[cfg(CONFIG_DAC_EMUL)]
pub mod emul {
    use super::*;
    use crate::bus::IrqCell;

    const CHANNELS: usize = 4;
    const MAX_RESOLUTION: u8 = 16;

    pub struct Chip {
        inner: IrqCell<hermes_kcore::dac::Emul<CHANNELS>>,
    }

    impl Chip {
        pub const fn new() -> Self {
            Self {
                inner: IrqCell::new(hermes_kcore::dac::Emul::new(MAX_RESOLUTION)),
            }
        }

        /// What's on the output now.
        pub fn output(&self, channel: u8) -> Option<u32> {
            self.inner.with(|emul| emul.output(channel))
        }
    }

    impl Default for Chip {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Dac for Chip {
        fn channel_setup(&self, channel: u8, resolution: u8) -> Result<(), DacError> {
            self.inner.with(|emul| emul.channel_setup(channel, resolution))
        }

        fn write_value(&self, channel: u8, value: u32) -> Result<(), DacError> {
            self.inner.with(|emul| emul.write_value(channel, value))
        }
    }

    macro_rules! define_emul {
        ($node:ident) => {
            pub mod $node {
                use super::*;

                pub static DAC: Chip = Chip::new();
                static API: DacRef = &DAC;

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_zephyr_dac_emul!(define_emul);
}
