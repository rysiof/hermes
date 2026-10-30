//! ARM generic timer, EL1 physical, as a one-shot alarm.

use super::{TICK_HZ, Timer};
use core::arch::asm;

const CTL_ENABLE: u64 = 1;

fn frequency() -> u64 {
    let hz: u64;
    // SAFETY: reads a read-only system register.
    unsafe { asm!("mrs {}, CNTFRQ_EL0", out(reg) hz) };
    hz
}

fn counter() -> u64 {
    let count: u64;
    // SAFETY: reads a read-only system register. The barrier stops it being
    // reordered ahead of earlier instructions.
    unsafe { asm!("isb", "mrs {}, CNTPCT_EL0", out(reg) count) };
    count
}

pub struct ArmGeneric;

impl Timer for ArmGeneric {
    const LINE: u32 = hermes_dt::labels::gtimer::IRQ;

    fn init() {
        // SAFETY: arms the timer for the far future, so nothing fires until asked.
        unsafe {
            asm!("msr CNTP_CVAL_EL0, {}", in(reg) u64::MAX);
            asm!("msr CNTP_CTL_EL0, {}", "isb", in(reg) CTL_ENABLE);
        }
    }

    fn now() -> u64 {
        counter() / (frequency() / TICK_HZ)
    }

    fn set_alarm(tick: u64) {
        let compare = tick.saturating_mul(frequency() / TICK_HZ);
        // SAFETY: only sets when this timer fires.
        unsafe { asm!("msr CNTP_CVAL_EL0, {}", "isb", in(reg) compare) };
    }

    fn on_interrupt() {
        // The line stays asserted until the compare value moves.
        Self::set_alarm(u64::MAX);
    }
}
