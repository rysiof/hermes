//! The Intel TCO timer in the ICH9's LPC bridge, as on q35. It counts in 0.6 s ticks, and resets when
//! it has run out twice, unless told not to. It's told not to from power on, with a bit in the root
//! complex's registers, and on real hardware may also be stopped by a pin.

use super::{Action, Watchdog, WatchdogError, Window};
use crate::shared::port::{read16, write16};
use crate::shared::{IrqCell, Mmio};
use crate::storage::pci;
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering::Relaxed};
use hermes_kcore::watchdog::{Lifecycle, select_tco};

const LPC_VENDOR: u16 = 0x8086;
const LPC_DEVICE: u16 = 0x2918;
const LPC_PMBASE: usize = 0x40;
const LPC_RCBA: usize = 0xf0;
const PMBASE_MASK: u32 = 0xff80;
const RCBA_MASK: u32 = 0xffff_c000;
const RCBA_ENABLE: u32 = 1;
/// Where firmware usually puts these if it's put them anywhere. It's mapped along with the IOAPIC.
const RCBA_ADDRESS: u32 = 0xfed1_c000;
const RCBA_GCS: usize = 0x3410;
const GCS_NO_REBOOT: u32 = 1 << 5;

const TCO_OFFSET: u16 = 0x60;
const RELOAD: u16 = 0x00;
const STATUS2: u16 = 0x06;
const CONTROL1: u16 = 0x08;
const TIMER_VALUE: u16 = 0x12;

const CONTROL1_HALT: u16 = 1 << 11;
const STATUS2_SECOND_TIMEOUT: u16 = 1 << 1;

struct State {
    lifecycle: Lifecycle,
    ticks: u16,
}

pub struct Tco {
    port_base: AtomicU16,
    caused_reset: AtomicBool,
    state: IrqCell<State>,
}

impl Tco {
    pub const fn new() -> Self {
        Self {
            port_base: AtomicU16::new(0),
            caused_reset: AtomicBool::new(false),
            state: IrqCell::new(State {
                lifecycle: Lifecycle::Idle,
                ticks: 0,
            }),
        }
    }

    fn port(&self, register: u16) -> u16 {
        self.port_base.load(Relaxed) + TCO_OFFSET + register
    }

    fn init(&self) -> Result<(), i32> {
        const NO_DEVICE: i32 = -19;
        let lpc = pci::find(LPC_VENDOR, LPC_DEVICE).ok_or(NO_DEVICE)?;
        let pm_base = (lpc.config_read32(LPC_PMBASE) & PMBASE_MASK) as u16;
        if pm_base == 0 {
            return Err(NO_DEVICE);
        }
        self.port_base.store(pm_base, Relaxed);

        // It may be going from before a warm reset, and shouldn't be until it's asked for.
        write16(self.port(CONTROL1), read16(self.port(CONTROL1)) | CONTROL1_HALT);
        if read16(self.port(STATUS2)) & STATUS2_SECOND_TIMEOUT != 0 {
            self.caused_reset.store(true, Relaxed);
            // Clears it by writing a one, by Intel's manual. QEMU's model takes what's written as
            // the new value, so there it takes writing a zero.
            write16(self.port(STATUS2), STATUS2_SECOND_TIMEOUT);
            if read16(self.port(STATUS2)) & STATUS2_SECOND_TIMEOUT != 0 {
                write16(self.port(STATUS2), 0);
            }
        }

        let mut rcba = lpc.config_read32(LPC_RCBA);
        if rcba & RCBA_ENABLE == 0 {
            rcba = RCBA_ADDRESS | RCBA_ENABLE;
            lpc.config_write32(LPC_RCBA, rcba);
        }
        let root_complex = Mmio((rcba & RCBA_MASK) as usize);
        root_complex.write(RCBA_GCS, root_complex.read(RCBA_GCS) & !GCS_NO_REBOOT);
        Ok(())
    }
}

impl Default for Tco {
    fn default() -> Self {
        Self::new()
    }
}

impl Watchdog for Tco {
    fn install_timeout(&self, window: Window, action: Action) -> Result<usize, WatchdogError> {
        if !matches!(action, Action::Reset) {
            return Err(WatchdogError::NotSupported);
        }
        let ticks = select_tco(window)?;
        self.state.with(|state| {
            let channel = state.lifecycle.install()?;
            state.ticks = ticks;
            Ok(channel)
        })
    }

    fn setup(&self) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.setup()?;
            write16(self.port(TIMER_VALUE), state.ticks);
            write16(self.port(CONTROL1), read16(self.port(CONTROL1)) & !CONTROL1_HALT);
            write16(self.port(RELOAD), 1);
            Ok(())
        })
    }

    fn feed(&self, channel: usize) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.feed(channel)?;
            write16(self.port(RELOAD), 1);
            Ok(())
        })
    }

    fn disable(&self) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.disable()?;
            write16(self.port(CONTROL1), read16(self.port(CONTROL1)) | CONTROL1_HALT);
            Ok(())
        })
    }

    fn caused_reset(&self) -> bool {
        self.caused_reset.load(Relaxed)
    }
}

macro_rules! define_tco {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static WATCHDOG: Tco = Tco::new();
            static API: &'static dyn Watchdog = &WATCHDOG;

            fn init(_device: &'static Device) -> Result<(), i32> {
                WATCHDOG.init()
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_intel_tco_wdt!(define_tco);
