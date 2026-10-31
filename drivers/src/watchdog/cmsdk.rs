//! The ARM CMSDK APB watchdog. Its first timeout raises an interrupt, and if that isn't cleared, the
//! next resets the machine, if its reset output goes anywhere, as the devicetree has to say. On the
//! MPS2 boards that interrupt is the NMI.
//!
//! Either a reset or a callback, not both. A callback comes at the first timeout, in the NMI, which
//! nothing can mask, so it can't use the kernel's locks or anything else that does: atomics, or
//! resetting the machine, are what it's good for. A reset takes two timeouts, and has the NMI wait.

use super::{Action, Watchdog, WatchdogError, Window};
use crate::shared::{IrqCell, Mmio};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use hermes_kcore::watchdog::{Lifecycle, select_ticks};

const LOAD: usize = 0x00;
const CONTROL: usize = 0x08;
const INT_CLEAR: usize = 0x0c;
const MASKED_STATUS: usize = 0x14;
const LOCK: usize = 0xc00;

const CONTROL_INTERRUPT: u32 = 1 << 0;
const CONTROL_RESET: u32 = 1 << 1;
const UNLOCK: u32 = 0x1acc_e551;
const RELOCK: u32 = 0;

const MAX_TICKS: u64 = u32::MAX as u64;

struct State {
    lifecycle: Lifecycle,
    ticks: u32,
    reset: bool,
}

pub struct CmsdkWatchdog {
    registers: Mmio,
    clock_hz: u64,
    reset_connected: bool,
    state: IrqCell<State>,
    // The NMI can arrive with `state` in use, so it only sees these.
    function: AtomicUsize,
    arg: AtomicUsize,
    resetting: AtomicBool,
}

impl CmsdkWatchdog {
    pub const fn new(address: usize, clock_hz: u32, reset_connected: bool) -> Self {
        Self {
            registers: Mmio(address),
            clock_hz: clock_hz as u64,
            reset_connected,
            state: IrqCell::new(State {
                lifecycle: Lifecycle::Idle,
                ticks: 0,
                reset: false,
            }),
            function: AtomicUsize::new(0),
            arg: AtomicUsize::new(0),
            resetting: AtomicBool::new(false),
        }
    }

    /// Writes are ignored unless unlocked, to keep something that's lost from stopping it.
    fn write(&self, offset: usize, value: u32) {
        self.registers.write(LOCK, UNLOCK);
        self.registers.write(offset, value);
        self.registers.write(LOCK, RELOCK);
    }

    /// Once expired, it's stopped, as it would raise the NMI again each timeout otherwise. If it's
    /// meant to reset, the interrupt has to stay uncleared for that to happen, so there's nothing to do.
    pub fn on_nmi(&self) -> bool {
        if self.registers.read(MASKED_STATUS) == 0 {
            return false;
        }
        if self.resetting.load(SeqCst) {
            return true;
        }
        self.write(CONTROL, 0);
        self.write(INT_CLEAR, 1);
        let function = self.function.load(SeqCst);
        if function != 0 {
            // SAFETY: only `install_timeout` stores anything here, and it's a `fn(usize)`.
            let function: fn(usize) = unsafe { core::mem::transmute(function) };
            function(self.arg.load(SeqCst));
        }
        true
    }
}

impl Watchdog for CmsdkWatchdog {
    fn install_timeout(&self, window: Window, action: Action) -> Result<usize, WatchdogError> {
        if matches!(action, Action::Reset) && !self.reset_connected {
            return Err(WatchdogError::NotSupported);
        }
        // It takes two of them to reset, so the time in the window is for both.
        let ticks = match action {
            Action::Reset => (select_ticks(window, self.clock_hz, 2 * MAX_TICKS)? / 2).max(1),
            Action::Callback(..) => select_ticks(window, self.clock_hz, MAX_TICKS)?,
        } as u32;
        self.state.with(|state| {
            let channel = state.lifecycle.install()?;
            state.ticks = ticks;
            match action {
                Action::Reset => state.reset = true,
                Action::Callback(function, arg) => {
                    state.reset = false;
                    self.arg.store(arg, SeqCst);
                    self.function.store(function as usize, SeqCst);
                }
            }
            Ok(channel)
        })
    }

    fn setup(&self) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.setup()?;
            self.write(LOAD, state.ticks);
            self.resetting.store(state.reset, SeqCst);
            let reset = if state.reset { CONTROL_RESET } else { 0 };
            self.write(CONTROL, CONTROL_INTERRUPT | reset);
            Ok(())
        })
    }

    /// Clearing the interrupt also reloads, which covers feeding it between its two timeouts.
    fn feed(&self, channel: usize) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.feed(channel)?;
            self.write(INT_CLEAR, 1);
            Ok(())
        })
    }

    fn disable(&self) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.disable()?;
            self.write(CONTROL, 0);
            self.function.store(0, SeqCst);
            Ok(())
        })
    }
}

macro_rules! define_cmsdk_watchdog {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static WATCHDOG: CmsdkWatchdog =
                CmsdkWatchdog::new(node::REG_ADDR, node::CLOCK_FREQUENCY, node::HERMES_RESET_CONNECTED);
            static API: &'static dyn Watchdog = &WATCHDOG;

            fn on_nmi() -> bool {
                WATCHDOG.on_nmi()
            }

            fn init(_device: &'static Device) -> Result<(), i32> {
                hermes_arch::set_nmi_handler(on_nmi);
                Ok(())
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_arm_cmsdk_watchdog!(define_cmsdk_watchdog);
