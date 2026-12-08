//! SiFive's GPIO, `sifive,gpio0`, as Zephyr's `gpio_sifive`; all its decisions are `hermes_kcore::gpio::sifive`'s.
//! Each pin has a PLIC line of its own, the node's first interrupt and those after it; only the pins its
//! `hermes,irq-pins` lists have theirs connected, as a small machine hasn't handlers for all 32, and only those can
//! interrupt. Every connected line runs the same handler, which takes whatever's pending. See `hermes::gpio`.

use crate::bus::{IrqCell, Mmio};
use hermes_kcore::gpio::sifive::SifiveGpio;
use hermes_kcore::gpio::{CALLBACK_SLOTS, CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt};
use hermes_kcore::irq::IrqClaim;

pub struct Port {
    inner: IrqCell<SifiveGpio<Mmio>>,
    count: u8,
    /// The pins whose lines are connected.
    irq_pins: u32,
}

impl Port {
    pub const fn new(base: usize, count: u8, irq_pins: &[u32]) -> Self {
        let mut mask = 0;
        let mut index = 0;
        while index < irq_pins.len() {
            mask |= 1 << irq_pins[index];
            index += 1;
        }
        Self {
            inner: IrqCell::new(SifiveGpio::new(Mmio(base), count)),
            count,
            irq_pins: mask,
        }
    }

    pub fn init(&self) {
        self.inner.with(SifiveGpio::init);
    }

    pub fn on_interrupt(&self) -> IrqClaim {
        let pending = self.inner.with(SifiveGpio::take_pending);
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
        if mode != PinInterrupt::Disabled && (pin >= 32 || self.irq_pins & 1 << pin == 0) {
            return Err(GpioError::Unsupported);
        }
        self.inner.with(|port| port.interrupt_configure(pin, mode))
    }

    fn add_callback(&self, pins: u32, handler: GpioHandler, arg: usize) -> Result<CallbackId, GpioError> {
        self.inner.with(|port| port.add_callback(pins, handler, arg))
    }

    fn remove_callback(&self, id: CallbackId) -> Result<(), GpioError> {
        self.inner.with(|port| port.remove_callback(id))
    }
}

macro_rules! define_sifive_gpio {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::gpio::GpioRef;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static PORT: Port = Port::new(node::REG_ADDR, node::NGPIOS as u8, &node::HERMES_IRQ_PINS);
            static API: GpioRef = &PORT;

            fn init(_device: &'static Device) -> Result<(), i32> {
                PORT.init();
                Ok(())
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

hermes_dt::dt_foreach_okay_sifive_gpio0!(define_sifive_gpio);
