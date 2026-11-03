//! The simulator's virtual-time timer.

use super::{TICK_HZ, Timer};

pub struct SimTimer;

impl Timer for SimTimer {
    const LINE: u32 = hermes_arch::TIMER_LINE;

    fn init() {}

    fn now() -> u64 {
        hermes_arch::ticks()
    }

    fn set_alarm(tick: u64) {
        hermes_arch::set_alarm(tick);
    }

    fn on_interrupt() {}

    /// The simulator's time is in ticks, and nothing finer.
    fn cycles() -> u64 {
        hermes_arch::ticks()
    }

    fn frequency() -> u64 {
        TICK_HZ
    }
}
