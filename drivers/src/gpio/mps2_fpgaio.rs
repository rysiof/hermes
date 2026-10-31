//! The LEDs and buttons of the MPS2 FPGA, each a register. There's nothing to interrupt with.

use crate::bus::{IrqCell, Mmio};
use hermes_kcore::gpio::latch::Latch;
use hermes_kcore::gpio::{CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt};

pub struct Port {
    inner: IrqCell<Latch<Mmio>>,
}

impl Port {
    pub const fn new(base: usize, count: u8, input_only: bool) -> Self {
        Self {
            inner: IrqCell::new(Latch::new(Mmio(base), 0, count, input_only)),
        }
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

    fn interrupt_configure(&self, _pin: u8, mode: PinInterrupt) -> Result<(), GpioError> {
        if mode == PinInterrupt::Disabled {
            Ok(())
        } else {
            Err(GpioError::Unsupported)
        }
    }

    fn add_callback(&self, _pins: u32, _handler: GpioHandler, _arg: usize) -> Result<CallbackId, GpioError> {
        Err(GpioError::Unsupported)
    }

    fn remove_callback(&self, _id: CallbackId) -> Result<(), GpioError> {
        Err(GpioError::NoSuchCallback)
    }
}

macro_rules! define_fpgaio {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::gpio::GpioRef;

            pub static PORT: Port = Port::new(
                hermes_dt::nodes::$node::REG_ADDR,
                hermes_dt::nodes::$node::NGPIOS as u8,
                hermes_dt::nodes::$node::INPUT_ONLY,
            );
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

hermes_dt::dt_foreach_okay_arm_mps2_fpgaio_gpio!(define_fpgaio);
