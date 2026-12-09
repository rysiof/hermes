//! Nordic's GPIO port, `nordic,nrf-gpio`, as Zephyr's `gpio_nrfx`; its decisions are `hermes_kcore::gpio::nrf`'s.
//! Interrupts are `Unsupported`, as they need GPIOTE. See `hermes::gpio`.

use crate::bus::{IrqCell, Mmio};
use hermes_kcore::gpio::nrf::NrfGpio;
use hermes_kcore::gpio::{CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt};

pub struct Port {
    inner: IrqCell<NrfGpio<Mmio>>,
    count: u8,
}

impl Port {
    pub const fn new(base: usize, count: u8) -> Self {
        Self {
            inner: IrqCell::new(NrfGpio::new(Mmio(base), count)),
            count,
        }
    }
}

impl GpioPort for Port {
    fn pin_count(&self) -> u8 {
        self.count
    }

    fn configure(&self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        self.inner.with(|port| port.configure(pin, config))
    }

    fn set(&self, pin: u8, active: bool) -> Result<(), GpioError> {
        self.inner.with(|port| port.set(pin, active))
    }

    fn get(&self, pin: u8) -> Result<bool, GpioError> {
        self.inner.with(|port| port.get(pin))
    }

    fn toggle(&self, pin: u8) -> Result<(), GpioError> {
        self.inner.with(|port| port.toggle(pin))
    }

    fn interrupt_configure(&self, pin: u8, mode: PinInterrupt) -> Result<(), GpioError> {
        self.inner.with(|port| port.interrupt_configure(pin, mode))
    }

    fn add_callback(&self, pins: u32, handler: GpioHandler, arg: usize) -> Result<CallbackId, GpioError> {
        self.inner.with(|port| port.add_callback(pins, handler, arg))
    }

    fn remove_callback(&self, id: CallbackId) -> Result<(), GpioError> {
        self.inner.with(|port| port.remove_callback(id))
    }
}

macro_rules! define_nrf_gpio {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::gpio::GpioRef;
            use hermes_dt::nodes::$node as node;

            pub static PORT: Port = Port::new(node::REG_ADDR, node::NGPIOS as u8);
            static API: GpioRef = &PORT;

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_nordic_nrf_gpio!(define_nrf_gpio);
