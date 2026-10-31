//! The Intel 6300ESB, on PCI: two stages counted one after the other, then a reset. Its first stage
//! could interrupt, though no model of it does, and Linux doesn't use that either, so it's turned off.
//! QEMU offers it to any machine with PCI, as `-device i6300esb`. It's not on a board unless asked
//! for, so it's in the devicetree disabled.

use super::{Action, Watchdog, WatchdogError, Window};
use crate::shared::IrqCell;
use crate::storage::pci;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use hermes_kcore::watchdog::{EsbTimeout, Lifecycle, select_esb};

const CONFIG_REGISTER: usize = 0x60;
const LOCK_REGISTER: usize = 0x68;
const CONFIG_INTERRUPT_NONE: u16 = 0b11;
const CONFIG_FAST_CLOCK: u16 = 1 << 2;
const LOCK_ENABLE: u8 = 1 << 1;

const STAGE1_PRELOAD: usize = 0x00;
const STAGE2_PRELOAD: usize = 0x04;
const RELOAD: usize = 0x0c;
const UNLOCK_1: u16 = 0x80;
const UNLOCK_2: u16 = 0x86;
const RELOAD_FEED: u16 = 1 << 8;
/// That it reset the machine. Bit 9 by Intel's manual, and it stays set through the reset, until
/// it's cleared by writing it.
const RELOAD_TIMED_OUT: u16 = 1 << 9;

struct State {
    lifecycle: Lifecycle,
    timeout: Option<EsbTimeout>,
    pci: Option<pci::Device>,
}

pub struct I6300Esb {
    vendor: u16,
    device: u16,
    bar_address: usize,
    registers: AtomicUsize,
    caused_reset: AtomicBool,
    state: IrqCell<State>,
}

impl I6300Esb {
    pub const fn new(vendor: u32, device: u32, bar_address: u32) -> Self {
        Self {
            vendor: vendor as u16,
            device: device as u16,
            bar_address: bar_address as usize,
            registers: AtomicUsize::new(0),
            caused_reset: AtomicBool::new(false),
            state: IrqCell::new(State {
                lifecycle: Lifecycle::Idle,
                timeout: None,
                pci: None,
            }),
        }
    }

    fn write16(&self, offset: usize, value: u16) {
        // SAFETY: inside the registers just mapped by `init`, as a 16-bit access, which is the width
        // that these want.
        unsafe { ((self.registers.load(Relaxed) + offset) as *mut u16).write_volatile(value) };
    }

    fn write32(&self, offset: usize, value: u32) {
        // SAFETY: as in `write16`.
        unsafe { ((self.registers.load(Relaxed) + offset) as *mut u32).write_volatile(value) };
    }

    fn read16(&self, offset: usize) -> u16 {
        // SAFETY: as in `write16`.
        unsafe { ((self.registers.load(Relaxed) + offset) as *const u16).read_volatile() }
    }

    /// Everything but the status needs this first, and it only lasts for one write.
    fn unlock(&self) {
        self.write16(RELOAD, UNLOCK_1);
        self.write16(RELOAD, UNLOCK_2);
    }

    /// Finds it, and notes and clears whether it was what reset the machine, so that it isn't taken
    /// to have caused later resets too. Absent, it's a device that didn't start.
    fn init(&self) -> Result<(), i32> {
        const NO_DEVICE: i32 = -19;
        let found = pci::find(self.vendor, self.device).ok_or(NO_DEVICE)?;
        self.registers.store(found.map_bar0(self.bar_address), Relaxed);
        self.state.with(|state| state.pci = Some(found));
        if self.read16(RELOAD) & RELOAD_TIMED_OUT != 0 {
            self.caused_reset.store(true, Relaxed);
        }
        self.unlock();
        self.write16(RELOAD, RELOAD_TIMED_OUT);
        // A warm reset of a real machine doesn't reach it, so it may still be running.
        found.config_write8(LOCK_REGISTER, 0);
        Ok(())
    }
}

impl Watchdog for I6300Esb {
    fn install_timeout(&self, window: Window, action: Action) -> Result<usize, WatchdogError> {
        if !matches!(action, Action::Reset) {
            return Err(WatchdogError::NotSupported);
        }
        let timeout = select_esb(window)?;
        self.state.with(|state| {
            state.pci.ok_or(WatchdogError::NoDevice)?;
            let channel = state.lifecycle.install()?;
            state.timeout = Some(timeout);
            Ok(channel)
        })
    }

    fn setup(&self) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.setup()?;
            let (Some(pci), Some(timeout)) = (state.pci, state.timeout) else {
                return Err(WatchdogError::NotInstalled);
            };
            let clock = if timeout.fast_clock { CONFIG_FAST_CLOCK } else { 0 };
            pci.config_write16(CONFIG_REGISTER, CONFIG_INTERRUPT_NONE | clock);
            self.unlock();
            self.write32(STAGE1_PRELOAD, timeout.preload);
            self.unlock();
            self.write32(STAGE2_PRELOAD, timeout.preload);
            pci.config_write8(LOCK_REGISTER, LOCK_ENABLE);
            Ok(())
        })
    }

    fn feed(&self, channel: usize) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.feed(channel)?;
            self.unlock();
            self.write16(RELOAD, RELOAD_FEED);
            Ok(())
        })
    }

    fn disable(&self) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.disable()?;
            if let Some(pci) = state.pci {
                pci.config_write8(LOCK_REGISTER, 0);
            }
            Ok(())
        })
    }

    fn caused_reset(&self) -> bool {
        self.caused_reset.load(Relaxed)
    }
}

macro_rules! define_i6300esb {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static WATCHDOG: I6300Esb = I6300Esb::new(node::VENDOR_ID, node::DEVICE_ID, node::BAR_ADDRESS);
            static API: &'static dyn Watchdog = &WATCHDOG;

            fn init(_device: &'static Device) -> Result<(), i32> {
                WATCHDOG.init()
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_i6300esb_pci!(define_i6300esb);
