//! An SPI controller in software only, with a NOR chip from `hermes_kcore::spi::sim` on the end of it.
//! It's what lets `hermes_kcore::storage::spi_nor` run under a kernel on every board. The same hand
//! wrote both sides, so this is good for what's above a controller, and says nothing about real ones.

use crate::bus::{BusLock, IrqCell};
use hermes_kcore::spi::sim::{SimNor, SimNorParams};
use hermes_kcore::spi::{ChipSelect, SpiConfig, SpiController, SpiError};

type Chip = SimNor<&'static mut [u8]>;

pub struct Controller {
    inner: BusLock<Option<Chip>>,
    hook: IrqCell<Option<fn()>>,
}

impl Controller {
    pub const fn new() -> Self {
        Self {
            inner: BusLock::new(None),
            hook: IrqCell::new(None),
        }
    }

    /// Puts the chip on the bus. Its memory is apart from this, so that it can be big and in `.bss`.
    pub fn start(&self, memory: &'static mut [u8], params: SimNorParams) -> Result<(), SpiError> {
        memory.fill(0xff);
        *self.inner.lock().ok_or(SpiError::Busy)? = Some(SimNor::new(memory, params));
        Ok(())
    }

    /// Something to run part way through each transaction, with the bus held and the chip selected, so
    /// that a test can have other threads run just when they shouldn't get anywhere.
    pub fn set_transfer_hook(&self, hook: Option<fn()>) {
        self.hook.with(|slot| *slot = hook);
    }

    /// A look at the chip.
    pub fn with_chip<R>(&self, f: impl FnOnce(&mut Chip) -> R) -> Result<R, SpiError> {
        let mut guard = self.inner.lock().ok_or(SpiError::Busy)?;
        Ok(f(guard.as_mut().ok_or(SpiError::Unsupported)?))
    }

    fn with_selected(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        body: impl FnOnce(&mut Chip, Option<fn()>),
    ) -> Result<(), SpiError> {
        if config.frequency == 0 {
            return Err(SpiError::Unsupported);
        }
        let mut guard = self.inner.lock().ok_or(SpiError::Busy)?;
        let chip = guard.as_mut().ok_or(SpiError::Unsupported)?;
        if let Some(cs) = cs {
            cs.set_active(true)?;
        }
        chip.select();
        body(chip, self.hook.with(|slot| *slot));
        chip.deselect();
        cs.map_or(Ok(()), |cs| cs.set_active(false))
    }
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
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
        self.with_selected(config, cs, |chip, hook| {
            for byte in command {
                chip.exchange(*byte);
            }
            if let Some(hook) = hook {
                hook();
            }
            for byte in out {
                chip.exchange(*byte);
            }
            for byte in input {
                *byte = chip.exchange(0);
            }
        })
    }

    fn transceive(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), SpiError> {
        let loopback = config.loopback;
        self.with_selected(config, cs, |chip, _| {
            for at in 0..tx.len().max(rx.len()) {
                let out = tx.get(at).copied().unwrap_or(0);
                let back = if loopback { out } else { chip.exchange(out) };
                if let Some(slot) = rx.get_mut(at) {
                    *slot = back;
                }
            }
        })
    }
}

macro_rules! define_sim_spi {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::spi::SpiRef;
            use core::cell::UnsafeCell;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            struct Memory(UnsafeCell<[u8; node::TARGET_SIZE as usize]>);
            // SAFETY: only `init` touches it, once, before anything else can run.
            unsafe impl Sync for Memory {}
            static MEMORY: Memory = Memory(UnsafeCell::new([0; node::TARGET_SIZE as usize]));

            pub static CONTROLLER: Controller = Controller::new();
            static API: SpiRef = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                // SAFETY: a device's `init` runs once, and this is the only use of it.
                let memory: &'static mut [u8] = unsafe { &mut *MEMORY.0.get() };
                let id = node::TARGET_JEDEC_ID;
                let params = SimNorParams {
                    jedec_id: [id[0] as u8, id[1] as u8, id[2] as u8],
                    sfdp: node::TARGET_SFDP,
                    busy_polls: node::TARGET_BUSY_POLLS,
                };
                CONTROLLER.start(memory, params).map_err(|_| -5)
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

hermes_dt::dt_foreach_okay_hermes_sim_spi!(define_sim_spi);
