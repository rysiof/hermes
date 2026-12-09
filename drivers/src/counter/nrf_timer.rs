//! Nordic's TIMER as a counter, Zephyr's `COUNTER_NRF_TIMER`: every `nordic,nrf-timer` but the one the kernel has
//! chosen for its clock. What it does is `hermes_kcore::counter::nrf_timer`'s; this keeps the callbacks and calls
//! them from its interrupt, outside its lock.

use super::{Callback, Counter, CounterError};
use crate::bus::Mmio;
use crate::shared::IrqCell;
use hermes_kcore::counter::nrf_timer::NrfTimer;

struct State {
    timer: NrfTimer<Mmio>,
    on_wrap: Option<Callback>,
    on_alarm: Option<Callback>,
}

pub struct NrfCounter {
    state: IrqCell<State>,
}

impl NrfCounter {
    pub const fn new(base: usize, bits: u32, prescaler: u32, clears_on_compare: bool) -> Self {
        Self {
            state: IrqCell::new(State {
                timer: NrfTimer::new(Mmio(base), bits, prescaler, clears_on_compare),
                on_wrap: None,
                on_alarm: None,
            }),
        }
    }

    pub fn init(&self) {
        self.state.with(|state| state.timer.init());
    }

    pub fn on_interrupt(&self) {
        let (wrap, alarm) = self.state.with(|state| {
            let events = state.timer.take_events();
            let wrap = if events.wrapped { state.on_wrap } else { None };
            let alarm = if events.alarm { state.on_alarm.take() } else { None };
            (wrap, alarm)
        });
        if let Some(callback) = wrap {
            callback.call();
        }
        if let Some(callback) = alarm {
            callback.call();
        }
    }
}

impl Counter for NrfCounter {
    fn start(&self) -> Result<(), CounterError> {
        self.state.with(|state| state.timer.start());
        Ok(())
    }

    fn stop(&self) -> Result<(), CounterError> {
        self.state.with(|state| state.timer.stop());
        Ok(())
    }

    fn read(&self) -> u64 {
        self.state.with(|state| u64::from(state.timer.read()))
    }

    fn frequency(&self) -> u64 {
        self.state.with(|state| state.timer.frequency())
    }

    fn top_value(&self) -> u64 {
        self.state.with(|state| u64::from(state.timer.top()))
    }

    fn set_top_value(&self, top: u64, on_wrap: Option<Callback>) -> Result<(), CounterError> {
        self.state.with(|state| {
            state.timer.set_top(top)?;
            state.on_wrap = on_wrap;
            Ok(())
        })
    }

    fn set_alarm(&self, ticks: u64, callback: fn(usize), arg: usize) -> Result<(), CounterError> {
        self.state.with(|state| {
            state.timer.set_alarm(ticks)?;
            state.on_alarm = Some(Callback::new(callback, arg));
            Ok(())
        })
    }

    fn cancel_alarm(&self) -> Result<(), CounterError> {
        self.state.with(|state| {
            state.timer.cancel_alarm();
            state.on_alarm = None;
        });
        Ok(())
    }
}

// Unused on a board whose only enabled TIMER is the kernel's clock.
#[allow(unused_macros)]
macro_rules! define_nrf_timer {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static COUNTER: NrfCounter = NrfCounter::new(
                node::REG_ADDR,
                node::MAX_BIT_WIDTH,
                node::PRESCALER,
                node::HERMES_QEMU_CLEARS_ON_COMPARE,
            );
            static API: &'static dyn Counter = &COUNTER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                COUNTER.init();
                Ok(())
            }

            pub fn on_interrupt() {
                COUNTER.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_unchosen_nordic_nrf_timer!(define_nrf_timer);
