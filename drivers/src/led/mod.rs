//! LEDs on GPIO pins, as Zephyr's `gpio-leds`. There's one to a device here. A brightness can only be all or nothing.

use crate::bus::{SetOnce, parent_api};
use crate::gpio::GpioRef;
use hermes_kcore::gpio::PinConfig;

/// Why an LED request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LedError {
    /// Whatever's behind it refused.
    Device,
    /// A brightness over 100.
    InvalidValue,
}

/// An LED. A device of this class has `&'static dyn Led` as its `api`.
pub trait Led: Sync {
    fn on(&self) -> Result<(), LedError>;
    fn off(&self) -> Result<(), LedError>;
    /// A percentage. All that a pin can do is all of it for anything but zero.
    fn set_brightness(&self, percent: u8) -> Result<(), LedError>;
    fn is_on(&self) -> Result<bool, LedError>;
}

/// How to find an LED, by its class alone.
pub type LedRef = &'static dyn Led;

pub struct GpioLed {
    port: SetOnce<GpioRef>,
    pin: u8,
    active_low: bool,
}

impl GpioLed {
    pub const fn new(pin: u8, active_low: bool) -> Self {
        Self {
            port: SetOnce::new(),
            pin,
            active_low,
        }
    }

    pub fn start(&self, path: &str) -> Result<(), i32> {
        let port: &'static GpioRef = parent_api(path)?;
        self.port.set(port);
        let mut config = PinConfig::output(false);
        config.active_low = self.active_low;
        port.configure(self.pin, config).map_err(|_| -5)
    }

    fn port(&self) -> Result<GpioRef, LedError> {
        self.port.get().copied().ok_or(LedError::Device)
    }
}

impl Led for GpioLed {
    fn on(&self) -> Result<(), LedError> {
        self.port()?.set(self.pin, true).map_err(|_| LedError::Device)
    }

    fn off(&self) -> Result<(), LedError> {
        self.port()?.set(self.pin, false).map_err(|_| LedError::Device)
    }

    fn set_brightness(&self, percent: u8) -> Result<(), LedError> {
        match percent {
            0 => self.off(),
            1..=100 => self.on(),
            _ => Err(LedError::InvalidValue),
        }
    }

    fn is_on(&self) -> Result<bool, LedError> {
        self.port()?.get(self.pin).map_err(|_| LedError::Device)
    }
}

#[cfg(CONFIG_LED_GPIO)]
macro_rules! define_led {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static LED: GpioLed = GpioLed::new(node::PIN as u8, node::ACTIVE_LOW);
            static API: LedRef = &LED;

            fn init(_device: &'static Device) -> Result<(), i32> {
                LED.start(node::GPIO_PATH)
            }

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PostKernel, init = init, api = &API);
        }
    };
}

#[cfg(CONFIG_LED_GPIO)]
hermes_dt::dt_foreach_okay_gpio_led!(define_led);
