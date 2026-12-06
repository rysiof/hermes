//! SiFive's SPI controller, `sifive,spi0`, as Zephyr's `spi_sifive`. All its decisions are in
//! `hermes_kcore::spi::sifive`. Polled.
//!
//! Its own chip selects are held by [`SpiController::hold_cs`]; a transaction given a [`ChipSelect`] moves
//! that one instead, and one given none moves none.

use crate::bus::{BusLock, Mmio};
use hermes_kcore::spi::sifive::Sifive;
use hermes_kcore::spi::{ChipSelect, SpiConfig, SpiController, SpiError};

pub struct Controller {
    inner: BusLock<Sifive<Mmio>>,
}

impl Controller {
    pub const fn new(base: usize, clock: u32) -> Self {
        Self {
            inner: BusLock::new(Sifive::new(Mmio(base), clock)),
        }
    }

    pub fn init(&self) -> Result<(), SpiError> {
        self.inner.lock().ok_or(SpiError::Busy)?.init();
        Ok(())
    }
}

/// Runs `body` with the chip selected, if there's one to select, and lets it go whatever happened.
fn selected<R>(cs: Option<&dyn ChipSelect>, body: impl FnOnce() -> Result<R, SpiError>) -> Result<R, SpiError> {
    if let Some(cs) = cs {
        cs.set_active(true)?;
    }
    let result = body();
    if let Some(cs) = cs {
        cs.set_active(false)?;
    }
    result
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
        let mut port = self.inner.lock().ok_or(SpiError::Busy)?;
        port.configure(config)?;
        let sent = command.len() + out.len();
        selected(cs, || {
            port.exchange(
                sent + input.len(),
                |at| {
                    if at < command.len() {
                        command[at]
                    } else {
                        out.get(at - command.len()).copied().unwrap_or(0)
                    }
                },
                |at, byte| {
                    if at >= sent {
                        input[at - sent] = byte;
                    }
                },
            )
        })
    }

    fn transceive(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), SpiError> {
        let mut port = self.inner.lock().ok_or(SpiError::Busy)?;
        port.configure(config)?;
        let length = tx.len().max(rx.len());
        selected(cs, || {
            port.exchange(
                length,
                |at| tx.get(at).copied().unwrap_or(0),
                |at, byte| {
                    if let Some(slot) = rx.get_mut(at) {
                        *slot = byte;
                    }
                },
            )
        })
    }

    fn hold_cs(&self, line: u8, active: bool) -> Result<(), SpiError> {
        self.inner.lock().ok_or(SpiError::Busy)?.hold_cs(line, active);
        Ok(())
    }
}

macro_rules! define_sifive {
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

hermes_dt::dt_foreach_okay_sifive_spi0!(define_sifive);
