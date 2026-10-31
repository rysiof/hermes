//! ARM PL022, as Zephyr's `spi_pl022`, polled. All its decisions are in `hermes_kcore::spi::pl022`.
//!
//! Its interrupt only tells someone the transmit FIFO has room. No transaction here waits for it, but
//! it's what makes the MPS2's shared lines something that can be tried for real.

use crate::bus::{BusLock, IrqCell, Mmio};
use hermes_kcore::irq::IrqClaim;
use hermes_kcore::pm::PmAction;
use hermes_kcore::spi::pl022::{Pl022, arm_interrupt, take_interrupt};
use hermes_kcore::spi::{ChipSelect, SpiConfig, SpiController, SpiError};

const EBUSY: i32 = 16;

/// Who to tell when there's room, and what to tell them.
type Notify = Option<(fn(usize), usize)>;

pub struct Controller {
    base: usize,
    inner: BusLock<Pl022<Mmio>>,
    notify: IrqCell<Notify>,
}

impl Controller {
    pub const fn new(base: usize, clock: u32) -> Self {
        Self {
            base,
            inner: BusLock::new(Pl022::new(Mmio(base), clock)),
            notify: IrqCell::new(None),
        }
    }

    pub fn init(&self) -> Result<(), SpiError> {
        self.inner.lock().ok_or(SpiError::Busy)?.init()
    }

    /// Calls `handler` once, from an interrupt, when the transmit FIFO has room, which with nothing
    /// being sent is straight away.
    pub fn notify_when_room(&self, handler: fn(usize), arg: usize) {
        self.notify.with(|slot| *slot = Some((handler, arg)));
        self.notify.with(|_| arm_interrupt(&mut Mmio(self.base)));
    }

    pub fn on_interrupt(&self) -> IrqClaim {
        if !self.notify.with(|_| take_interrupt(&mut Mmio(self.base))) {
            return IrqClaim::NotMine;
        }
        if let Some((handler, arg)) = self.notify.with(|slot| slot.take()) {
            handler(arg);
        }
        IrqClaim::Handled
    }

    /// Never waits for the bus, as it can be called with interrupts masked.
    pub fn power(&self, action: PmAction) -> Result<(), i32> {
        let mut port = self.inner.try_lock().ok_or(-EBUSY)?;
        port.set_suspended(matches!(action, PmAction::Suspend | PmAction::TurnOff));
        Ok(())
    }
}

impl SpiController for Controller {
    fn transfer(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        command: &[u8],
        out: &[u8],
        input: &mut [u8],
    ) -> Result<(), SpiError> {
        self.inner
            .lock()
            .ok_or(SpiError::Busy)?
            .transfer(config, cs, command, out, input)
    }

    fn transceive(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), SpiError> {
        self.inner.lock().ok_or(SpiError::Busy)?.transceive(config, cs, tx, rx)
    }
}

macro_rules! define_pl022 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::spi::SpiRef;
            use hermes_kcore::device::Device;

            pub static CONTROLLER: Controller =
                Controller::new(hermes_dt::nodes::$node::REG_ADDR, hermes_dt::nodes::$node::CLOCK_FREQUENCY);
            static API: SpiRef = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CONTROLLER.init().map_err(|_| -19)
            }

            fn power(_device: &'static Device, action: PmAction) -> Result<(), i32> {
                CONTROLLER.power(action)
            }

            pub fn interrupt(_arg: usize) -> IrqClaim {
                CONTROLLER.on_interrupt()
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                pm = power,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_arm_pl022!(define_pl022);
