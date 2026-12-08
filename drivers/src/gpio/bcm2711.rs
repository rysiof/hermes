//! The BCM2711's GPIO banks, `brcm,bcm2711-gpio`, as Zephyr's `gpio_bcm2711`; all their decisions are
//! `hermes_kcore::gpio::bcm2711`'s. A bank is a child of the pin controller, whose registers it shares: its `reg`
//! is its first pin. Interrupts are `Unsupported`, as QEMU models none of the block's detect registers. See
//! `hermes::gpio`.
//!
//! The banks share registers, GPFSEL2 and the pull registers among them, each changed by a read and a write, so
//! every bank's changes are made holding the block's one lock, which with several CPUs keeps the others out too.

use crate::bus::{IrqCell, Mmio};
use hermes_kcore::gpio::bcm2711::Bcm2711Gpio;
use hermes_kcore::gpio::{CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt};

/// The block's, for all its banks.
static BLOCK: IrqCell<()> = IrqCell::new(());

pub struct Bank {
    inner: IrqCell<Bcm2711Gpio<Mmio>>,
    count: u8,
}

impl Bank {
    pub const fn new(base: usize, offset: u32, count: u8) -> Self {
        Self {
            inner: IrqCell::new(Bcm2711Gpio::new(Mmio(base), offset, count)),
            count,
        }
    }
}

impl Bank {
    fn with<R>(&self, f: impl FnOnce(&mut Bcm2711Gpio<Mmio>) -> R) -> R {
        BLOCK.with(|_| self.inner.with(f))
    }
}

impl GpioPort for Bank {
    fn pin_count(&self) -> u8 {
        self.count
    }

    fn configure(&self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        self.with(|bank| bank.configure(pin, config))
    }

    fn set(&self, pin: u8, active: bool) -> Result<(), GpioError> {
        self.with(|bank| bank.set(pin, active))
    }

    fn get(&self, pin: u8) -> Result<bool, GpioError> {
        self.with(|bank| bank.get(pin))
    }

    fn toggle(&self, pin: u8) -> Result<(), GpioError> {
        self.with(|bank| bank.toggle(pin))
    }

    fn interrupt_configure(&self, pin: u8, mode: PinInterrupt) -> Result<(), GpioError> {
        self.with(|bank| bank.interrupt_configure(pin, mode))
    }

    fn add_callback(&self, pins: u32, handler: GpioHandler, arg: usize) -> Result<CallbackId, GpioError> {
        self.with(|bank| bank.add_callback(pins, handler, arg))
    }

    fn remove_callback(&self, id: CallbackId) -> Result<(), GpioError> {
        self.with(|bank| bank.remove_callback(id))
    }
}

macro_rules! define_bcm2711_gpio {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::gpio::GpioRef;
            use hermes_dt::nodes::$node as node;

            pub static BANK: Bank = Bank::new(node::PARENT::REG_ADDR, node::REG_ADDR as u32, node::NGPIOS as u8);
            static API: GpioRef = &BANK;

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_brcm_bcm2711_gpio!(define_bcm2711_gpio);
