//! The PC's HPET: a 64-bit main counter going up, with comparators. The count is never going to reach
//! its top in practice, and the only thing that can make it wrap sooner is writing it, so it can't.
//! Zephyr uses it as its system timer. Here the first comparator is an alarm.

use super::{Callback, Counter, CounterError};
use crate::shared::IrqCell;
use hermes_kcore::counter::{Comparator, check_alarm};

const CAPABILITIES: usize = 0x000;
const CONFIG: usize = 0x010;
const MAIN_COUNTER: usize = 0x0f0;
const TIMER0_CONFIG: usize = 0x100;
const TIMER0_COMPARATOR: usize = 0x108;

const PERIOD_SHIFT: u32 = 32;
const CONFIG_ENABLE: u64 = 1 << 0;
const TIMER_INTERRUPT: u64 = 1 << 2;
const TIMER_ROUTE_SHIFT: u32 = 9;
const TIMER_ROUTE_CAPABILITY_SHIFT: u32 = 32;

const FEMTOS_PER_SECOND: u64 = 1_000_000_000_000_000;

/// Some 10 microseconds at QEMU's 100 MHz, for writing the comparator and checking it took.
const COMPARATOR: Comparator = Comparator { min_ticks: 1000 };

struct State {
    target: Option<u64>,
    on_alarm: Option<Callback>,
}

pub struct Hpet {
    base: usize,
    line: u32,
    state: IrqCell<State>,
}

impl Hpet {
    pub const fn new(base: usize, line: u32) -> Self {
        Self {
            base,
            line,
            state: IrqCell::new(State {
                target: None,
                on_alarm: None,
            }),
        }
    }

    fn read(&self, offset: usize) -> u64 {
        // SAFETY: registers from the devicetree's address, all 64 bits wide.
        unsafe { ((self.base + offset) as *const u64).read_volatile() }
    }

    fn write(&self, offset: usize, value: u64) {
        // SAFETY: as in `read`.
        unsafe { ((self.base + offset) as *mut u64).write_volatile(value) }
    }

    fn timer_config(&self) -> u64 {
        u64::from(self.line) << TIMER_ROUTE_SHIFT
    }

    /// Its comparator takes only the lines its capabilities list. A devicetree that says otherwise
    /// would have an alarm that never rang.
    fn init(&self) -> Result<(), i32> {
        let capability = self.read(TIMER0_CONFIG) >> TIMER_ROUTE_CAPABILITY_SHIFT;
        if capability >> self.line & 1 == 0 {
            return Err(-22);
        }
        self.write(TIMER0_CONFIG, self.timer_config());
        Ok(())
    }

    pub fn on_interrupt(&self) {
        let callback = self.state.with(|state| {
            let target = state.target?;
            // Edge-triggered, so there's no status to go by. It has to have got there, or this is
            // what's left of a cancelled alarm.
            if COMPARATOR.armed_in_time(target, self.read(MAIN_COUNTER)) {
                return None;
            }
            self.write(TIMER0_CONFIG, self.timer_config());
            state.target = None;
            state.on_alarm.take()
        });
        if let Some(callback) = callback {
            callback.call();
        }
    }
}

impl Counter for Hpet {
    fn start(&self) -> Result<(), CounterError> {
        self.write(CONFIG, self.read(CONFIG) | CONFIG_ENABLE);
        Ok(())
    }

    fn stop(&self) -> Result<(), CounterError> {
        self.write(CONFIG, self.read(CONFIG) & !CONFIG_ENABLE);
        Ok(())
    }

    fn read(&self) -> u64 {
        self.read(MAIN_COUNTER)
    }

    fn frequency(&self) -> u64 {
        FEMTOS_PER_SECOND / (self.read(CAPABILITIES) >> PERIOD_SHIFT)
    }

    fn top_value(&self) -> u64 {
        u64::MAX
    }

    fn set_top_value(&self, _top: u64, _on_wrap: Option<Callback>) -> Result<(), CounterError> {
        Err(CounterError::NotSupported)
    }

    fn set_alarm(&self, ticks: u64, callback: fn(usize), arg: usize) -> Result<(), CounterError> {
        check_alarm(ticks, u64::MAX)?;
        self.state.with(|state| {
            if state.target.is_some() {
                return Err(CounterError::Busy);
            }
            state.on_alarm = Some(Callback::new(callback, arg));
            self.write(TIMER0_CONFIG, self.timer_config() | TIMER_INTERRUPT);
            // A comparator fires only as the count goes past, so one written too late would take
            // the age of the universe. Stopped, the count isn't going to get to anything.
            let mut step = ticks;
            loop {
                let target = COMPARATOR.target(self.read(MAIN_COUNTER), step);
                self.write(TIMER0_COMPARATOR, target);
                if COMPARATOR.armed_in_time(target, self.read(MAIN_COUNTER)) {
                    state.target = Some(target);
                    return Ok(());
                }
                step = step.saturating_mul(2);
            }
        })
    }

    fn cancel_alarm(&self) -> Result<(), CounterError> {
        self.state.with(|state| {
            self.write(TIMER0_CONFIG, self.timer_config());
            state.target = None;
            state.on_alarm = None;
        });
        Ok(())
    }
}

macro_rules! define_hpet {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static COUNTER: Hpet = Hpet::new(node::REG_ADDR, node::IRQ);
            static API: &'static dyn Counter = &COUNTER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                COUNTER.init()
            }

            pub fn on_interrupt() {
                COUNTER.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_intel_hpet!(define_hpet);
