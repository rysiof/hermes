//! A counter on the simulator's virtual time, at the kernel's tick rate, as in Zephyr's
//! `zephyr,native-sim-counter`.

use super::segmented::{DownTimer, SegmentCounter};
use crate::timer::TICK_HZ;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub struct SimCounter {
    line: u32,
    started: AtomicU64,
}

impl SimCounter {
    pub const fn new(line: u32) -> Self {
        Self {
            line,
            started: AtomicU64::new(0),
        }
    }
}

impl DownTimer for SimCounter {
    const MIN_LOAD: u64 = 1;
    const MAX_LOAD: u64 = 1 << 40;

    fn frequency(&self) -> u64 {
        TICK_HZ
    }

    fn run(&self, ticks: u64) {
        let now = hermes_arch::ticks();
        self.started.store(now, Relaxed);
        hermes_arch::device_timer_set(self.line, now + ticks);
    }

    fn halt(&self) {
        hermes_arch::device_timer_cancel(self.line);
    }

    fn elapsed(&self, _load: u64) -> u64 {
        hermes_arch::ticks() - self.started.load(Relaxed)
    }

    fn period_ended(&self, load: u64) -> bool {
        self.elapsed(load) >= load
    }
}

macro_rules! define_sim_counter {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::counter::Counter;
            use hermes_dt::nodes::$node as node;

            static COUNTER: SegmentCounter<SimCounter> =
                SegmentCounter::new(SimCounter::new(node::IRQ), u32::MAX as u64);
            static API: &'static dyn Counter = &COUNTER;

            pub fn on_interrupt() {
                COUNTER.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_zephyr_native_sim_counter!(define_sim_counter);
