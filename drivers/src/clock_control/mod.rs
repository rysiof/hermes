//! Clock controllers. What one is, and the arithmetic, are in `hermes_kcore::clock_control`.

pub use hermes_kcore::clock_control::{ClockControl, ClockError, ClockStatus};

/// How to find a clock controller, by its class alone.
pub type ClockRef = &'static dyn ClockControl;

#[cfg(CONFIG_CLOCK_CONTROL_FIXED)]
pub mod fixed {
    //! A crystal, as `fixed-clock`.
    use super::*;
    use hermes_kcore::clock_control::FixedClock;

    macro_rules! define_fixed {
        ($node:ident) => {
            pub mod $node {
                use super::*;

                pub static CLOCK: FixedClock = FixedClock {
                    rate: hermes_dt::nodes::$node::CLOCK_FREQUENCY,
                };
                static API: ClockRef = &CLOCK;

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_fixed_clock!(define_fixed);
}

#[cfg(CONFIG_CLOCK_CONTROL_RPI)]
pub mod rpi {
    //! What the Raspberry Pi firmware has, through its mailbox, which is the parent in the devicetree.
    use super::*;
    use crate::bus::SetOnce;
    use crate::mbox::MboxError;
    use crate::mbox::bcm2835::Chip;
    use hermes_kcore::mbox::property;

    const ON: u32 = 1;
    const OFF: u32 = 0;
    /// What says a clock's not there, in the answer about its state.
    const STATE_ABSENT: u32 = 1 << 1;

    pub struct Firmware {
        mailbox: SetOnce<Chip>,
    }

    impl Firmware {
        pub const fn new() -> Self {
            Self {
                mailbox: SetOnce::new(),
            }
        }

        pub fn start(&self, mailbox: &'static Chip) {
            self.mailbox.set(mailbox);
        }

        fn ask(&self, tag: u32, values: &[u32], response: usize) -> Result<[u32; property::MAX_VALUES], ClockError> {
            let mailbox = self.mailbox.get().ok_or(ClockError::Device)?;
            mailbox.property(tag, values, response).map_err(|error| match error {
                MboxError::InvalidChannel | MboxError::TooLong | MboxError::Malformed => ClockError::NotSupported,
                _ => ClockError::Device,
            })
        }
    }

    impl Default for Firmware {
        fn default() -> Self {
            Self::new()
        }
    }

    impl ClockControl for Firmware {
        fn on(&self, clock: u32) -> Result<(), ClockError> {
            self.ask(property::SET_CLOCK_STATE, &[clock, ON], 2).map(|_| ())
        }

        fn off(&self, clock: u32) -> Result<(), ClockError> {
            self.ask(property::SET_CLOCK_STATE, &[clock, OFF], 2).map(|_| ())
        }

        fn rate(&self, clock: u32) -> Result<u32, ClockError> {
            let answer = self.ask(property::GET_CLOCK_RATE, &[clock], 2)?;
            if answer[0] != clock {
                return Err(ClockError::Device);
            }
            Ok(answer[1])
        }

        fn status(&self, clock: u32) -> ClockStatus {
            match self.ask(property::GET_CLOCK_STATE, &[clock], 2) {
                Ok(answer) if answer[1] & STATE_ABSENT != 0 => ClockStatus::Unknown,
                Ok(answer) if answer[1] & ON != 0 => ClockStatus::On,
                Ok(_) => ClockStatus::Off,
                Err(_) => ClockStatus::Unknown,
            }
        }

        fn set_rate(&self, clock: u32, rate: u32) -> Result<u32, ClockError> {
            Ok(self.ask(property::SET_CLOCK_RATE, &[clock, rate, 0], 2)?[1])
        }
    }

    macro_rules! define_rpi {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_kcore::device::Device;

                pub static CLOCKS: Firmware = Firmware::new();
                static API: ClockRef = &CLOCKS;

                fn init(_device: &'static Device) -> Result<(), i32> {
                    CLOCKS.start(&crate::mbox::bcm2835::MBOX);
                    Ok(())
                }

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, init = init, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_raspberrypi_firmware_clocks!(define_rpi);
}
