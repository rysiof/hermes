//! Analog to digital converters. What one is, the emulator and the XADC's protocol are in
//! `hermes_kcore::adc`. An ADC's `api` in the device model is an `AdcRef`.

pub use hermes_kcore::adc::{Adc, AdcError, ChannelConfig, Gain, Reference, Sequence, raw_to_millivolts};

/// How to find an ADC, by its class alone.
pub type AdcRef = &'static dyn Adc;

#[cfg(CONFIG_ADC_EMUL)]
pub mod emul {
    //! Inputs a test sets, as Zephyr's `adc_emul`. It shows what's above an ADC, and nothing else.

    use super::*;
    use crate::bus::IrqCell;

    const CHANNELS: usize = 8;
    const MAX_RESOLUTION: u8 = 16;

    pub struct Chip {
        inner: IrqCell<hermes_kcore::adc::Emul<CHANNELS>>,
    }

    impl Chip {
        pub const fn new(reference_mv: u32, vdd_mv: u32) -> Self {
            Self {
                inner: IrqCell::new(hermes_kcore::adc::Emul::new(reference_mv, vdd_mv, MAX_RESOLUTION)),
            }
        }

        pub fn set_input(&self, channel: u8, millivolts: u32) -> Result<(), AdcError> {
            self.inner.with(|emul| emul.set_input(channel, millivolts))
        }

        pub fn reads(&self) -> u32 {
            self.inner.with(|emul| emul.reads())
        }
    }

    impl Adc for Chip {
        fn channel_count(&self) -> u8 {
            CHANNELS as u8
        }

        fn reference_mv(&self) -> u32 {
            self.inner.with(|emul| emul.reference_mv())
        }

        fn channel_setup(&self, config: &ChannelConfig) -> Result<(), AdcError> {
            self.inner.with(|emul| emul.channel_setup(config))
        }

        fn read(&self, sequence: &mut Sequence) -> Result<(), AdcError> {
            self.inner.with(|emul| emul.read(sequence))
        }
    }

    macro_rules! define_emul {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_dt::nodes::$node as node;

                pub static ADC: Chip = Chip::new(node::REF_INTERNAL_MV, node::REF_VDD_MV);
                static API: AdcRef = &ADC;

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_zephyr_adc_emul!(define_emul);
}

#[cfg(CONFIG_ADC_XADC)]
pub mod xadc {
    //! The XADC on a Zynq. QEMU's doesn't convert anything, and holds what its registers were last
    //! written, with its interface to them modelled, so that's what a test can check.

    use super::*;
    use crate::bus::{BusLock, Mmio};
    use hermes_kcore::adc::xadc::{CHANNELS, REFERENCE_MV, Xadc};

    pub struct Chip {
        inner: BusLock<Xadc<Mmio>>,
    }

    impl Chip {
        pub const fn new(base: usize) -> Self {
            Self {
                inner: BusLock::new(Xadc::new(Mmio(base))),
            }
        }

        pub fn init(&self) -> Result<(), AdcError> {
            self.inner.lock().ok_or(AdcError::Busy)?.init()
        }
    }

    impl Adc for Chip {
        fn channel_count(&self) -> u8 {
            (u32::BITS - CHANNELS.leading_zeros()) as u8
        }

        fn reference_mv(&self) -> u32 {
            REFERENCE_MV
        }

        fn channel_setup(&self, config: &ChannelConfig) -> Result<(), AdcError> {
            self.inner.lock().ok_or(AdcError::Busy)?.channel_setup(config)
        }

        fn read(&self, sequence: &mut Sequence) -> Result<(), AdcError> {
            self.inner.lock().ok_or(AdcError::Busy)?.read(sequence)
        }
    }

    macro_rules! define_xadc {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_dt::nodes::$node as node;
                use hermes_kcore::device::Device;

                pub static ADC: Chip = Chip::new(node::REG_ADDR);
                static API: AdcRef = &ADC;

                fn init(_device: &'static Device) -> Result<(), i32> {
                    ADC.init().map_err(|_| -5)
                }

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, init = init, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_xlnx_zynq_xadc_1_00_a!(define_xadc);
}
