//! Pulse width modulation. What it is and SiFive's are in `hermes_kcore::pwm`.

pub use hermes_kcore::pwm::{
    Capture, CaptureCallback, CaptureConfig, CaptureError, CaptureKind, CaptureMode, Polarity, Pwm, PwmError,
};

/// How to find a controller, by its class alone.
pub type PwmRef = &'static dyn Pwm;

#[cfg(CONFIG_PWM_EMUL)]
pub mod emul {
    use super::*;
    use crate::bus::IrqCell;
    pub use hermes_kcore::pwm::EmulChannel;

    const CHANNELS: usize = 4;

    pub struct Chip {
        inner: IrqCell<hermes_kcore::pwm::Emul<CHANNELS>>,
    }

    impl Chip {
        pub const fn new(rate: u64) -> Self {
            Self {
                inner: IrqCell::new(hermes_kcore::pwm::Emul::new(rate)),
            }
        }

        pub fn channel(&self, channel: u8) -> Option<EmulChannel> {
            self.inner.with(|emul| emul.channel(channel))
        }

        pub fn level_at(&self, channel: u8, cycle: u32) -> Option<bool> {
            self.inner.with(|emul| emul.level_at(channel, cycle))
        }

        /// What a capture on `channel` sees: its input going to each level at each time, in cycles of a
        /// count that doesn't wrap. A finished measurement goes to the callback from here, in the caller,
        /// as there's no interrupt.
        pub fn feed_edges(&self, channel: u8, edges: impl IntoIterator<Item = (u64, bool)>) {
            for (time, level) in edges {
                if let Some((callback, user, result)) = self.inner.with(|emul| emul.edge(channel, time, level)) {
                    callback(channel, result, user);
                }
            }
        }

        /// Plays `cycles` periods of what channel `from` is set to put out into the capture on `to`, from
        /// `start`, as if one were wired to the other. Nothing if `from` was never set.
        pub fn play(&self, from: u8, to: u8, start: u64, cycles: usize) {
            if let Some(output) = self.channel(from) {
                self.feed_edges(
                    to,
                    hermes_kcore::pwm::capture::edges_of(start, output.period, output.pulse, output.polarity, cycles),
                );
            }
        }
    }

    impl Pwm for Chip {
        fn cycles_per_second(&self, channel: u8) -> Result<u64, PwmError> {
            if usize::from(channel) >= CHANNELS {
                return Err(PwmError::InvalidChannel);
            }
            Ok(self.inner.with(|emul| emul.rate()))
        }

        fn set_cycles(&self, channel: u8, period: u32, pulse: u32, polarity: Polarity) -> Result<(), PwmError> {
            self.inner.with(|emul| emul.set(channel, period, pulse, polarity))
        }

        fn configure_capture(
            &self,
            channel: u8,
            config: CaptureConfig,
            callback: CaptureCallback,
            user: usize,
        ) -> Result<(), PwmError> {
            self.inner
                .with(|emul| emul.configure_capture(channel, config, callback, user))
        }

        fn enable_capture(&self, channel: u8) -> Result<(), PwmError> {
            self.inner.with(|emul| emul.enable_capture(channel))
        }

        fn disable_capture(&self, channel: u8) -> Result<(), PwmError> {
            self.inner.with(|emul| emul.disable_capture(channel))
        }
    }

    macro_rules! define_emul {
        ($node:ident) => {
            pub mod $node {
                use super::*;

                pub static PWM: Chip = Chip::new(hermes_dt::nodes::$node::CLOCK_FREQUENCY as u64);
                static API: PwmRef = &PWM;

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_zephyr_pwm_emul!(define_emul);
}

#[cfg(CONFIG_PWM_SIFIVE)]
pub mod sifive {
    //! On the FU540, with one interrupt for each compare. They're not wanted for making a waveform.

    use super::*;
    use crate::bus::{IrqCell, Mmio};
    use hermes_kcore::pwm::sifive::{CHANNELS, SifivePwm};

    pub struct Chip {
        inner: IrqCell<SifivePwm<Mmio>>,
        rate: u64,
    }

    impl Chip {
        pub const fn new(base: usize, rate: u64) -> Self {
            Self {
                inner: IrqCell::new(SifivePwm::new(Mmio(base))),
                rate,
            }
        }

        pub fn init(&self) {
            self.inner.with(|chip| chip.init());
        }
    }

    impl Pwm for Chip {
        fn cycles_per_second(&self, channel: u8) -> Result<u64, PwmError> {
            if channel >= CHANNELS {
                return Err(PwmError::InvalidChannel);
            }
            Ok(self.rate)
        }

        fn set_cycles(&self, channel: u8, period: u32, pulse: u32, polarity: Polarity) -> Result<(), PwmError> {
            self.inner
                .with(|chip| chip.set_cycles(channel, period, pulse, polarity))
        }
    }

    macro_rules! define_sifive {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_dt::nodes::$node as node;
                use hermes_kcore::device::Device;

                pub static PWM: Chip = Chip::new(node::REG_ADDR, node::CLOCK_FREQUENCY as u64);
                static API: PwmRef = &PWM;

                fn init(_device: &'static Device) -> Result<(), i32> {
                    PWM.init();
                    Ok(())
                }

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, init = init, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_sifive_pwm0!(define_sifive);
}
