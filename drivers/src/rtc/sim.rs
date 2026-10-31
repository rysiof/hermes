//! A clock on the simulator's virtual time. As in Zephyr's `zephyr,rtc-emul`, it holds no real time
//! until it's told, starting at the beginning of 1970, which FAT doesn't believe.

use super::{AlarmSlot, Rtc, SecondsClock};
use crate::timer::TICK_HZ;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub struct SimRtc {
    line: u32,
    /// What it said when the simulator's ticks were at zero.
    base: AtomicU64,
    alarm: AlarmSlot,
}

impl SimRtc {
    pub const fn new(line: u32) -> Self {
        Self {
            line,
            base: AtomicU64::new(0),
            alarm: AlarmSlot::new(),
        }
    }

    pub fn on_interrupt(&self) {
        self.alarm.fire();
    }
}

impl SecondsClock for SimRtc {
    const MAX_SECONDS: u64 = u64::MAX / TICK_HZ;

    fn alarm_slot(&self) -> &AlarmSlot {
        &self.alarm
    }

    fn seconds(&self) -> u64 {
        self.base.load(Relaxed) + hermes_arch::ticks() / TICK_HZ
    }

    /// Takes in the fraction of a second that's gone by, as if set exactly on one.
    fn set_seconds(&self, seconds: u64) {
        self.base
            .store(seconds.wrapping_sub(hermes_arch::ticks() / TICK_HZ), Relaxed);
    }

    fn arm(&self, seconds: u64) {
        let tick = seconds.wrapping_sub(self.base.load(Relaxed)) * TICK_HZ;
        hermes_arch::device_timer_set(self.line, tick);
    }

    fn disarm(&self) {
        hermes_arch::device_timer_cancel(self.line);
    }
}

macro_rules! define_sim_rtc {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            static RTC: SimRtc = SimRtc::new(node::IRQ);
            static API: &'static dyn Rtc = &RTC;

            pub fn on_interrupt() {
                RTC.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_zephyr_rtc_emul!(define_sim_rtc);
