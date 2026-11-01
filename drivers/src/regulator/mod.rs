//! Regulators. How many people want one on is `hermes_kcore::regulator`, and this has the pin.

use crate::bus::{SetOnce, parent_api};
use crate::gpio::GpioRef;
use crate::shared::IrqCell;
use hermes_kcore::gpio::PinConfig;
use hermes_kcore::regulator::{Change, EnableCount};
pub use hermes_kcore::regulator::{Regulator, RegulatorError};

/// How to find a regulator, by its class alone.
pub type RegulatorRef = &'static dyn Regulator;

pub struct Fixed {
    port: SetOnce<GpioRef>,
    pin: u8,
    microvolts: u32,
    count: IrqCell<EnableCount>,
}

impl Fixed {
    pub const fn new(pin: u8, microvolts: u32, always_on: bool) -> Self {
        Self {
            port: SetOnce::new(),
            pin,
            microvolts,
            count: IrqCell::new(EnableCount::new(always_on)),
        }
    }

    pub fn start(&self, path: &str) -> Result<(), i32> {
        let port: &'static GpioRef = parent_api(path)?;
        self.port.set(port);
        let on = self.count.with(|count| count.is_enabled());
        port.configure(self.pin, PinConfig::output(on)).map_err(|_| -5)
    }

    fn port(&self) -> Result<GpioRef, RegulatorError> {
        self.port.get().copied().ok_or(RegulatorError::Device)
    }
}

impl Regulator for Fixed {
    fn enable(&self) -> Result<(), RegulatorError> {
        let port = self.port()?;
        // All one step, so that somebody else's disable can't come between the count and the pin.
        self.count.with(|count| {
            if count.enable() == Change::TurnOn && port.set(self.pin, true).is_err() {
                count.undo_enable();
                return Err(RegulatorError::Device);
            }
            Ok(())
        })
    }

    fn disable(&self) -> Result<(), RegulatorError> {
        let port = self.port()?;
        self.count.with(|count| {
            if count.disable()? == Change::TurnOff {
                port.set(self.pin, false).map_err(|_| RegulatorError::Device)?;
            }
            Ok(())
        })
    }

    fn is_enabled(&self) -> bool {
        self.count.with(|count| count.is_enabled())
    }

    fn microvolts(&self) -> Result<u32, RegulatorError> {
        Ok(self.microvolts)
    }
}

#[cfg(CONFIG_REGULATOR_FIXED)]
macro_rules! define_fixed {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static REGULATOR: Fixed = Fixed::new(node::PIN as u8, node::REGULATOR_MIN_MICROVOLT, node::REGULATOR_ALWAYS_ON);
            static API: RegulatorRef = &REGULATOR;

            fn init(_device: &'static Device) -> Result<(), i32> {
                REGULATOR.start(node::GPIO_PATH)
            }

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PostKernel, init = init, api = &API);
        }
    };
}

#[cfg(CONFIG_REGULATOR_FIXED)]
hermes_dt::dt_foreach_okay_regulator_fixed!(define_fixed);
