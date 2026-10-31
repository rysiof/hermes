//! A watchdog on the simulator's virtual time, which does for real what its hardware would. It can
//! replace the process, as a reset does on this board, or end it, as the devicetree says, or it can
//! call something. Virtual time moves only with kernel activity, so it can't catch a `loop {}`.

use super::{Action, Watchdog, WatchdogError, Window};
use crate::shared::{Callback, IrqCell};
use crate::timer::TICK_HZ;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use hermes_arch::WatchdogBite;
use hermes_kcore::watchdog::{Lifecycle, select_ticks};

struct State {
    lifecycle: Lifecycle,
    ticks: u64,
    callback: Option<Callback>,
    /// It has called it, and now waits to be told what next.
    fired: bool,
}

pub struct SimWatchdog {
    line: u32,
    exit_on_bite: bool,
    caused_reset: AtomicBool,
    state: IrqCell<State>,
}

impl SimWatchdog {
    pub const fn new(line: u32, exit_on_bite: bool) -> Self {
        Self {
            line,
            exit_on_bite,
            caused_reset: AtomicBool::new(false),
            state: IrqCell::new(State {
                lifecycle: Lifecycle::Idle,
                ticks: 0,
                callback: None,
                fired: false,
            }),
        }
    }

    fn arm(&self, state: &State) {
        let at = hermes_arch::ticks() + state.ticks;
        match state.callback {
            Some(_) => hermes_arch::device_timer_set(self.line, at),
            None if self.exit_on_bite => hermes_arch::watchdog_arm(at, WatchdogBite::EndProcess),
            None => hermes_arch::watchdog_arm(at, WatchdogBite::ReplaceProcess),
        }
    }

    fn disarm(&self) {
        hermes_arch::device_timer_cancel(self.line);
        hermes_arch::watchdog_disarm();
    }

    fn init(&self) {
        self.caused_reset.store(hermes_arch::watchdog_take_bitten(), Relaxed);
    }

    pub fn on_interrupt(&self) {
        let callback = self.state.with(|state| {
            state.fired = true;
            state.callback
        });
        if let Some(callback) = callback {
            callback.call();
        }
    }
}

impl Watchdog for SimWatchdog {
    fn install_timeout(&self, window: Window, action: Action) -> Result<usize, WatchdogError> {
        let ticks = select_ticks(window, TICK_HZ, u64::MAX / 2)?;
        self.state.with(|state| {
            let channel = state.lifecycle.install()?;
            state.ticks = ticks;
            state.callback = match action {
                Action::Reset => None,
                Action::Callback(function, arg) => Some(Callback::new(function, arg)),
            };
            Ok(channel)
        })
    }

    fn setup(&self) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.setup()?;
            state.fired = false;
            self.arm(state);
            Ok(())
        })
    }

    fn feed(&self, channel: usize) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.feed(channel)?;
            // Like hardware that has stopped, it doesn't care any more.
            if !state.fired {
                self.arm(state);
            }
            Ok(())
        })
    }

    fn disable(&self) -> Result<(), WatchdogError> {
        self.state.with(|state| {
            state.lifecycle.disable()?;
            self.disarm();
            state.callback = None;
            Ok(())
        })
    }

    fn caused_reset(&self) -> bool {
        self.caused_reset.load(Relaxed)
    }
}

macro_rules! define_sim_watchdog {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static WATCHDOG: SimWatchdog = SimWatchdog::new(node::IRQ, node::EXIT_ON_BITE);
            static API: &'static dyn Watchdog = &WATCHDOG;

            fn init(_device: &'static Device) -> Result<(), i32> {
                WATCHDOG.init();
                Ok(())
            }

            pub fn on_interrupt() {
                WATCHDOG.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_sim_watchdog!(define_sim_watchdog);
