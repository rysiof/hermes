//! The ARM CMSDK APB timer: 32 bits counting down, reloading, with one interrupt and no way to
//! compare, so an alarm is one more thing for the counter to count to. Zephyr offers its top value
//! and no alarm. The MPS2 boards have two.

use super::segmented::{DownTimer, SegmentCounter};
use crate::shared::Mmio;

const CTRL: usize = 0x00;
const VALUE: usize = 0x04;
const RELOAD: usize = 0x08;
const INT_STATUS: usize = 0x0c;

const CTRL_ENABLE: u32 = 1 << 0;
const CTRL_INTERRUPT: u32 = 1 << 3;
const INT_PENDING: u32 = 1;

pub struct CmsdkTimer {
    registers: Mmio,
    clock_hz: u64,
}

impl CmsdkTimer {
    pub const fn new(address: usize, clock_hz: u32) -> Self {
        Self {
            registers: Mmio(address),
            clock_hz: clock_hz as u64,
        }
    }
}

impl DownTimer for CmsdkTimer {
    /// A microsecond, for time to take the interrupt, which it's no use interrupting sooner than.
    const MIN_LOAD: u64 = 25;
    const MAX_LOAD: u64 = 1 << 32;

    fn frequency(&self) -> u64 {
        self.clock_hz
    }

    /// A count from N takes N + 1 ticks. Writing the reload value may or may not change the
    /// count, depending on whose model of it this is, so both get written.
    fn run(&self, ticks: u64) {
        self.registers.write(CTRL, 0);
        self.registers.write(RELOAD, (ticks - 1) as u32);
        self.registers.write(VALUE, (ticks - 1) as u32);
        self.registers.write(INT_STATUS, INT_PENDING);
        self.registers.write(CTRL, CTRL_ENABLE | CTRL_INTERRUPT);
    }

    fn halt(&self) {
        self.registers.write(CTRL, 0);
    }

    fn elapsed(&self, load: u64) -> u64 {
        // The count is only known to belong to this period if it hasn't ended afterwards. If it has,
        // that count might be from either side of the end, so it takes another.
        let so_far = |value: u32| (load - 1).saturating_sub(u64::from(value));
        let value = self.registers.read(VALUE);
        if self.registers.read(INT_STATUS) & INT_PENDING == 0 {
            return so_far(value);
        }
        load + so_far(self.registers.read(VALUE))
    }

    fn period_ended(&self, _load: u64) -> bool {
        self.registers.read(INT_STATUS) & INT_PENDING != 0
    }
}

macro_rules! define_cmsdk_timer {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::counter::Counter;
            use hermes_dt::nodes::$node as node;

            static COUNTER: SegmentCounter<CmsdkTimer> =
                SegmentCounter::new(CmsdkTimer::new(node::REG_ADDR, node::CLOCK_FREQUENCY), u32::MAX as u64);
            static API: &'static dyn Counter = &COUNTER;

            pub fn on_interrupt() {
                COUNTER.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_arm_cmsdk_timer!(define_cmsdk_timer);
