//! ARM PL061 GPIO. All its decisions are in `hermes_kcore::gpio::pl061`. Its interrupt can share a
//! line, as far as this is concerned, so it's always connected as one. See `hermes::gpio`.

use crate::bus::{IrqCell, Mmio};
use hermes_kcore::gpio::pl061::{PINS, Pl061};
use hermes_kcore::gpio::{CALLBACK_SLOTS, CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt};
use hermes_kcore::irq::IrqClaim;

pub struct Port {
    inner: IrqCell<Pl061<Mmio>>,
}

impl Port {
    pub const fn new(base: usize) -> Self {
        Self {
            inner: IrqCell::new(Pl061::new(Mmio(base))),
        }
    }

    pub fn init(&self) -> Result<(), GpioError> {
        self.inner.with(Pl061::init)
    }

    pub fn on_interrupt(&self) -> IrqClaim {
        let pending = self.inner.with(Pl061::take_pending);
        if pending == 0 {
            return IrqClaim::NotMine;
        }
        for slot in 0..CALLBACK_SLOTS {
            // Out of the cell, as what's called may well use the port.
            if let Some((handler, pins, arg)) = self.inner.with(|port| port.call_for(slot, pending)) {
                handler(pins, arg);
            }
        }
        IrqClaim::Handled
    }
}

impl GpioPort for Port {
    fn pin_count(&self) -> u8 {
        PINS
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

macro_rules! define_pl061 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::gpio::GpioRef;
            use hermes_kcore::device::Device;

            pub static PORT: Port = Port::new(hermes_dt::nodes::$node::REG_ADDR);
            static API: GpioRef = &PORT;

            fn init(_device: &'static Device) -> Result<(), i32> {
                PORT.init().map_err(|_| -19)
            }

            pub fn interrupt(_arg: usize) -> IrqClaim {
                PORT.on_interrupt()
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_arm_pl061!(define_pl061);
