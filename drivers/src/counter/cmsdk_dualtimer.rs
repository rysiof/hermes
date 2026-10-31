//! The ARM CMSDK APB dual timer: two independent 32-bit down counters and one interrupt between
//! them. The first is the count, reloading at the top value. The second is the alarm, one-shot.
//! Zephyr uses only the first.

use super::{Callback, Counter, CounterError};
use crate::shared::{IrqCell, Mmio};
use hermes_kcore::counter::{check_alarm, up_from_down};

const COUNT_MODULE: usize = 0x00;
const ALARM_MODULE: usize = 0x20;

const LOAD: usize = 0x00;
const VALUE: usize = 0x04;
const CONTROL: usize = 0x08;
const INT_CLEAR: usize = 0x0c;
const MASKED_STATUS: usize = 0x14;

const CONTROL_ONE_SHOT: u32 = 1 << 0;
const CONTROL_32_BIT: u32 = 1 << 1;
const CONTROL_INTERRUPT: u32 = 1 << 5;
const CONTROL_PERIODIC: u32 = 1 << 6;
const CONTROL_ENABLE: u32 = 1 << 7;

const COUNT_MODE: u32 = CONTROL_32_BIT | CONTROL_INTERRUPT | CONTROL_PERIODIC;
const ALARM_MODE: u32 = CONTROL_32_BIT | CONTROL_INTERRUPT | CONTROL_ONE_SHOT;

const DEFAULT_TOP: u64 = u32::MAX as u64;

struct State {
    top: u64,
    running: bool,
    alarm_set: bool,
    on_alarm: Option<Callback>,
    on_wrap: Option<Callback>,
}

pub struct CmsdkDualTimer {
    registers: Mmio,
    clock_hz: u64,
    state: IrqCell<State>,
}

impl CmsdkDualTimer {
    pub const fn new(address: usize, clock_hz: u32) -> Self {
        Self {
            registers: Mmio(address),
            clock_hz: clock_hz as u64,
            state: IrqCell::new(State {
                top: DEFAULT_TOP,
                running: false,
                alarm_set: false,
                on_alarm: None,
                on_wrap: None,
            }),
        }
    }

    fn init(&self) {
        self.registers.write(COUNT_MODULE + CONTROL, COUNT_MODE);
        self.registers.write(COUNT_MODULE + LOAD, DEFAULT_TOP as u32);
        self.registers.write(ALARM_MODULE + CONTROL, ALARM_MODE);
    }

    fn set_running(&self, module: usize, mode: u32, on: bool) {
        self.registers
            .write(module + CONTROL, if on { mode | CONTROL_ENABLE } else { mode });
    }

    fn take_interrupt(&self, module: usize) -> bool {
        if self.registers.read(module + MASKED_STATUS) == 0 {
            return false;
        }
        self.registers.write(module + INT_CLEAR, 1);
        true
    }

    pub fn on_interrupt(&self) {
        let (wrap, alarm) = self.state.with(|state| {
            let wrapped = self.take_interrupt(COUNT_MODULE);
            let alarmed = self.take_interrupt(ALARM_MODULE);
            if alarmed {
                state.alarm_set = false;
                self.set_running(ALARM_MODULE, ALARM_MODE, false);
            }
            (
                if wrapped { state.on_wrap } else { None },
                if alarmed { state.on_alarm.take() } else { None },
            )
        });
        if let Some(callback) = wrap {
            callback.call();
        }
        if let Some(callback) = alarm {
            callback.call();
        }
    }
}

impl Counter for CmsdkDualTimer {
    fn start(&self) -> Result<(), CounterError> {
        self.state.with(|state| {
            state.running = true;
            self.set_running(COUNT_MODULE, COUNT_MODE, true);
            if state.alarm_set {
                self.set_running(ALARM_MODULE, ALARM_MODE, true);
            }
        });
        Ok(())
    }

    fn stop(&self) -> Result<(), CounterError> {
        self.state.with(|state| {
            state.running = false;
            self.set_running(COUNT_MODULE, COUNT_MODE, false);
            self.set_running(ALARM_MODULE, ALARM_MODE, false);
        });
        Ok(())
    }

    fn read(&self) -> u64 {
        let top = self.state.with(|state| state.top);
        up_from_down(u64::from(self.registers.read(COUNT_MODULE + VALUE)), top)
    }

    fn frequency(&self) -> u64 {
        self.clock_hz
    }

    fn top_value(&self) -> u64 {
        self.state.with(|state| state.top)
    }

    fn set_top_value(&self, top: u64, on_wrap: Option<Callback>) -> Result<(), CounterError> {
        if top == 0 || top > DEFAULT_TOP {
            return Err(CounterError::Invalid);
        }
        self.state.with(|state| {
            if state.alarm_set {
                return Err(CounterError::Busy);
            }
            state.top = top;
            state.on_wrap = on_wrap;
            self.registers.write(COUNT_MODULE + LOAD, top as u32);
            Ok(())
        })
    }

    fn set_alarm(&self, ticks: u64, callback: fn(usize), arg: usize) -> Result<(), CounterError> {
        self.state.with(|state| {
            check_alarm(ticks, state.top)?;
            if state.alarm_set {
                return Err(CounterError::Busy);
            }
            state.alarm_set = true;
            state.on_alarm = Some(Callback::new(callback, arg));
            self.set_running(ALARM_MODULE, ALARM_MODE, false);
            self.registers.write(ALARM_MODULE + INT_CLEAR, 1);
            // One tick more than it's loaded with, as with the count, and it needs something to count.
            self.registers.write(ALARM_MODULE + LOAD, (ticks as u32 - 1).max(1));
            if state.running {
                self.set_running(ALARM_MODULE, ALARM_MODE, true);
            }
            Ok(())
        })
    }

    fn cancel_alarm(&self) -> Result<(), CounterError> {
        self.state.with(|state| {
            state.alarm_set = false;
            state.on_alarm = None;
            self.set_running(ALARM_MODULE, ALARM_MODE, false);
            self.registers.write(ALARM_MODULE + INT_CLEAR, 1);
            Ok(())
        })
    }
}

macro_rules! define_cmsdk_dualtimer {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static COUNTER: CmsdkDualTimer = CmsdkDualTimer::new(node::REG_ADDR, node::CLOCK_FREQUENCY);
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

hermes_dt::dt_foreach_okay_arm_cmsdk_dtimer!(define_cmsdk_dualtimer);
