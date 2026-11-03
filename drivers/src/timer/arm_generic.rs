//! ARM generic timer, EL1 physical, as a one-shot alarm. Its registers are the same on 32-bit
//! Arm, by other names.

use super::{Timer, cycles_to_ticks, ticks_to_cycles};

const CTL_ENABLE: u32 = 1;

#[cfg(target_arch = "aarch64")]
mod registers {
    use core::arch::asm;

    pub fn frequency() -> u64 {
        let hz: u64;
        // SAFETY: reads a read-only system register.
        unsafe { asm!("mrs {}, CNTFRQ_EL0", out(reg) hz) };
        hz
    }

    pub fn counter() -> u64 {
        let count: u64;
        // SAFETY: reads a read-only system register. The barrier stops it being
        // reordered ahead of earlier instructions.
        unsafe { asm!("isb", "mrs {}, CNTPCT_EL0", out(reg) count) };
        count
    }

    pub fn set_compare(value: u64) {
        // SAFETY: only sets when this timer fires.
        unsafe { asm!("msr CNTP_CVAL_EL0, {}", "isb", in(reg) value) };
    }

    pub fn set_control(value: u32) {
        // SAFETY: only turns this timer on or off.
        unsafe { asm!("msr CNTP_CTL_EL0, {}", "isb", in(reg) u64::from(value)) };
    }
}

#[cfg(target_arch = "arm")]
mod registers {
    use core::arch::asm;

    pub fn frequency() -> u64 {
        let hz: u32;
        // SAFETY: reads CNTFRQ.
        unsafe { asm!("mrc p15, 0, {}, c14, c0, 0", out(reg) hz) };
        u64::from(hz)
    }

    pub fn counter() -> u64 {
        let (low, high): (u32, u32);
        // SAFETY: reads CNTPCT, in one go. The barrier is as on AArch64.
        unsafe { asm!("isb", "mrrc p15, 0, {}, {}, c14", out(reg) low, out(reg) high) };
        u64::from(high) << 32 | u64::from(low)
    }

    pub fn set_compare(value: u64) {
        // SAFETY: CNTP_CVAL: only sets when this timer fires.
        unsafe { asm!("mcrr p15, 2, {}, {}, c14", "isb", in(reg) value as u32, in(reg) (value >> 32) as u32) };
    }

    pub fn set_control(value: u32) {
        // SAFETY: CNTP_CTL: only turns this timer on or off.
        unsafe { asm!("mcr p15, 0, {}, c14, c2, 1", "isb", in(reg) value) };
    }
}

use registers::{counter, frequency, set_compare, set_control};

pub struct ArmGeneric;

impl Timer for ArmGeneric {
    const LINE: u32 = hermes_dt::labels::gtimer::IRQ;

    fn init() {
        // Armed for the far future, so nothing fires until asked.
        set_compare(u64::MAX);
        set_control(CTL_ENABLE);
    }

    fn now() -> u64 {
        cycles_to_ticks(counter(), frequency())
    }

    fn set_alarm(tick: u64) {
        set_compare(ticks_to_cycles(tick, frequency()));
    }

    fn on_interrupt() {
        // The line stays asserted until the compare value moves.
        set_compare(u64::MAX);
    }

    fn cycles() -> u64 {
        counter()
    }

    fn frequency() -> u64 {
        frequency()
    }
}
