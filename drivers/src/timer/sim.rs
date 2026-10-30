//! The simulator's virtual-time timer.

use super::Timer;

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
}
