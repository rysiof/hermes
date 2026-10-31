//! An I2C bus in software only, with an AT24 from `hermes_kcore::i2c::sim` on the end of it, moved
//! by the same bit-banging as a real one is. The same hand wrote both sides, so this is good for what's
//! above a bus, and says nothing about real ones.

use crate::bus::{BusLock, IrqCell};
use hermes_kcore::i2c::bitbang::{BitBang, I2cLines};
use hermes_kcore::i2c::sim::{At24Params, At24Target, WireBus};
use hermes_kcore::i2c::{I2cBus, I2cError, I2cMsg};

type Chip = WireBus<At24Target<&'static mut [u8]>>;

/// The wires, and something to do part way through a transfer.
struct Wires {
    chip: Chip,
    hook: Option<fn()>,
    delays: u32,
}

/// Well after the START and address, with the data still to go.
const HOOK_AFTER_DELAYS: u32 = 40;

impl I2cLines for Wires {
    fn set_scl(&mut self, high: bool) {
        self.chip.set_scl(high);
    }

    fn set_sda(&mut self, high: bool) {
        self.chip.set_sda(high);
    }

    fn read_scl(&mut self) -> bool {
        self.chip.read_scl()
    }

    fn read_sda(&mut self) -> bool {
        self.chip.read_sda()
    }

    fn delay(&mut self) {
        self.chip.delay();
        self.delays += 1;
        if self.delays == HOOK_AFTER_DELAYS
            && let Some(hook) = self.hook
        {
            hook();
        }
    }
}

pub struct Bus {
    inner: BusLock<Option<BitBang<Wires>>>,
    hook: IrqCell<Option<fn()>>,
    after_hook: IrqCell<Option<fn()>>,
}

impl Bus {
    pub const fn new() -> Self {
        Self {
            inner: BusLock::new(None),
            hook: IrqCell::new(None),
            after_hook: IrqCell::new(None),
        }
    }

    /// Puts the chip on the bus. Its memory is apart from this, so that it can be big and in `.bss`.
    pub fn start(&self, memory: &'static mut [u8], params: At24Params) -> Result<(), I2cError> {
        memory.fill(0xff);
        let wires = Wires {
            chip: WireBus::new(At24Target::new(memory, params)),
            hook: None,
            delays: 0,
        };
        *self.inner.lock().ok_or(I2cError::Busy)? = Some(BitBang::new(wires));
        Ok(())
    }

    /// Something to run part way through each transfer, with the bus held and the wires in the middle
    /// of a byte, so that a test can have other threads run just when they shouldn't get anywhere.
    pub fn set_transfer_hook(&self, hook: Option<fn()>) {
        self.hook.with(|slot| *slot = hook);
    }

    /// Something to run after each transfer, with the bus free again. A bus isn't handed over in turn, so
    /// otherwise a thread going straight on to its next transfer usually gets there first, and a test
    /// wouldn't get anything in between them.
    pub fn set_after_transfer_hook(&self, hook: Option<fn()>) {
        self.after_hook.with(|slot| *slot = hook);
    }

    /// A look at the wires and what's on them.
    pub fn with_wires<R>(&self, f: impl FnOnce(&mut Chip) -> R) -> Result<R, I2cError> {
        let mut guard = self.inner.lock().ok_or(I2cError::Busy)?;
        let wires = guard.as_mut().ok_or(I2cError::Device)?;
        Ok(f(&mut wires.lines().chip))
    }
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

impl I2cBus for Bus {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        let mut guard = self.inner.lock().ok_or(I2cError::Busy)?;
        let wires = guard.as_mut().ok_or(I2cError::Device)?;
        let lines = wires.lines();
        lines.hook = self.hook.with(|slot| *slot);
        lines.delays = 0;
        let result = wires.transfer(address, messages);
        drop(guard);
        if let Some(hook) = self.after_hook.with(|slot| *slot) {
            hook();
        }
        result
    }
}

macro_rules! define_sim_i2c {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::i2c::I2cRef;
            use core::cell::UnsafeCell;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            struct Memory(UnsafeCell<[u8; node::TARGET_SIZE as usize]>);
            // SAFETY: only `init` touches it, once, before anything else can run.
            unsafe impl Sync for Memory {}
            static MEMORY: Memory = Memory(UnsafeCell::new([0; node::TARGET_SIZE as usize]));

            pub static BUS: Bus = Bus::new();
            static API: I2cRef = &BUS;

            fn init(_device: &'static Device) -> Result<(), i32> {
                // SAFETY: a device's `init` runs once, and this is the only use of it.
                let memory: &'static mut [u8] = unsafe { &mut *MEMORY.0.get() };
                let params = At24Params {
                    address: node::TARGET_ADDRESS as u8,
                    page_size: node::TARGET_PAGE_SIZE as usize,
                    address_bytes: (node::TARGET_ADDRESS_WIDTH / 8) as u8,
                    write_cycle_polls: node::TARGET_WRITE_POLLS,
                };
                BUS.start(memory, params).map_err(|_| -5)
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

hermes_dt::dt_foreach_okay_hermes_sim_i2c!(define_sim_i2c);
