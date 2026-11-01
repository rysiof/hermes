//! RISC-V CLINT `mtime` and `mtimecmp`, as a one-shot alarm.

use super::{TICK_HZ, Timer};
use hermes_dt::labels::clint as node;

#[cfg(not(CONFIG_RISCV_S_MODE))]
const MTIMECMP: usize = node::REG_ADDR + 0x4000 + node::HART as usize * 8;
const MTIME: usize = node::REG_ADDR + 0xbff8;
const CYCLES_PER_TICK: u64 = node::CLOCK_FREQUENCY as u64 / TICK_HZ;

#[cfg(target_pointer_width = "64")]
fn mtime() -> u64 {
    // SAFETY: CLINT register from the devicetree.
    unsafe { (MTIME as *const u64).read_volatile() }
}

#[cfg(target_pointer_width = "32")]
fn mtime() -> u64 {
    let (low, high) = (MTIME as *const u32, (MTIME + 4) as *const u32);
    // SAFETY: CLINT registers from the devicetree. Rereads if the low half wrapped
    // between the reads of the high half.
    unsafe {
        loop {
            let before = high.read_volatile();
            let value = low.read_volatile();
            if high.read_volatile() == before {
                return (before as u64) << 32 | value as u64;
            }
        }
    }
}

/// Only machine mode can have this, so it has to be asked.
#[cfg(CONFIG_RISCV_S_MODE)]
fn set_mtimecmp(value: u64) {
    hermes_arch::shim_set_timer(value);
}

#[cfg(all(target_pointer_width = "64", not(CONFIG_RISCV_S_MODE)))]
fn set_mtimecmp(value: u64) {
    // SAFETY: CLINT register from the devicetree.
    unsafe { (MTIMECMP as *mut u64).write_volatile(value) };
}

#[cfg(all(target_pointer_width = "32", not(CONFIG_RISCV_S_MODE)))]
fn set_mtimecmp(value: u64) {
    let (low, high) = (MTIMECMP as *mut u32, (MTIMECMP + 4) as *mut u32);
    // SAFETY: CLINT registers from the devicetree. Raising the low half first means
    // no intermediate value can be earlier than both the old and the new deadline.
    unsafe {
        low.write_volatile(u32::MAX);
        high.write_volatile((value >> 32) as u32);
        low.write_volatile(value as u32);
    }
}

pub struct Clint;

impl Timer for Clint {
    const LINE: u32 = crate::intc::plic::TIMER_LINE;

    fn init() {
        set_mtimecmp(u64::MAX);
    }

    fn now() -> u64 {
        mtime() / CYCLES_PER_TICK
    }

    fn set_alarm(tick: u64) {
        set_mtimecmp(tick.saturating_mul(CYCLES_PER_TICK));
    }

    fn on_interrupt() {
        // Writing mtimecmp is what clears the interrupt, and the kernel always
        // programs the next alarm, but it mustn't re-fire if that comes later.
        set_mtimecmp(u64::MAX);
    }
}
