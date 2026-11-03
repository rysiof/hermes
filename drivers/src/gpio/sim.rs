//! A GPIO port in software only. A test drives its inputs with `drive`, and callbacks run there and
//! then, in the caller, rather than in an interrupt. That and the rest are written by the same hand as
//! what's tested against it, so a test on this shows nothing about hardware.

use crate::bus::IrqCell;
use hermes_kcore::gpio::sim::SimPort;
use hermes_kcore::gpio::{CALLBACK_SLOTS, CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt};

pub struct Port {
    inner: IrqCell<SimPort>,
}

impl Port {
    pub const fn new(count: u8) -> Self {
        Self {
            inner: IrqCell::new(SimPort::new(count)),
        }
    }

    fn dispatch(&self, pending: u32) {
        if pending == 0 {
            return;
        }
        for slot in 0..CALLBACK_SLOTS {
            if let Some((handler, pins, arg)) = self.inner.with(|port| port.call_for(slot, pending)) {
                handler(pins, arg);
            }
        }
    }

    /// What the world outside does to a line.
    pub fn drive(&self, pin: u8, high: bool) -> Result<(), GpioError> {
        let pending = self.inner.with(|port| port.drive(pin, high))?;
        self.dispatch(pending);
        Ok(())
    }
}

impl GpioPort for Port {
    fn pin_count(&self) -> u8 {
        self.inner.with(|port| port.count())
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
        let pending = self.inner.with(|port| port.interrupt_configure(pin, mode))?;
        self.dispatch(pending);
        Ok(())
    }

    fn add_callback(&self, pins: u32, handler: GpioHandler, arg: usize) -> Result<CallbackId, GpioError> {
        self.inner.with(|port| port.add_callback(pins, handler, arg))
    }

    fn remove_callback(&self, id: CallbackId) -> Result<(), GpioError> {
        self.inner.with(|port| port.remove_callback(id))
    }
}

macro_rules! define_sim_gpio {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::gpio::GpioRef;

            pub static PORT: Port = Port::new(hermes_dt::nodes::$node::NGPIOS as u8);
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

hermes_dt::dt_foreach_okay_hermes_sim_gpio!(define_sim_gpio);

/// The port at this devicetree path, for what drives its lines from outside, as the simulated
/// sensors' interrupt lines do.
pub fn port_at(path: &str) -> Option<&'static Port> {
    // Unused when there are none.
    let _ = path;
    macro_rules! find {
        ($node:ident) => {
            if hermes_dt::nodes::$node::PATH == path {
                return Some(&$node::PORT);
            }
        };
    }
    hermes_dt::dt_foreach_okay_hermes_sim_gpio!(find);
    None
}
