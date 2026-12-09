//! RISC-V CLINT `mtime` and `mtimecmp`, as a one-shot alarm.

use super::{Timer, cycles_to_ticks, ticks_to_cycles};
use hermes_dt::labels::clint as node;

#[cfg(not(CONFIG_RISCV_S_MODE))]
const MTIMECMP: usize = node::REG_ADDR + 0x4000 + node::HART as usize * 8;
#[cfg(not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI))]
const MTIME: usize = node::REG_ADDR + 0xbff8;
const FREQUENCY: u64 = node::CLOCK_FREQUENCY as u64;

/// The firmware keeps the CLINT to itself, and gives supervisor mode the time CSR instead.
#[cfg(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)]
fn mtime() -> u64 {
    let time: u64;
    // SAFETY: reads a read-only CSR, which mcounteren.TM lets supervisor mode read.
    unsafe { core::arch::asm!("csrr {}, time", out(reg) time, options(nomem, nostack)) };
    time
}

#[cfg(all(target_pointer_width = "64", not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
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
#[cfg(all(
    CONFIG_RISCV_S_MODE,
    not(CONFIG_RISCV_ISA_EXT_SSTC),
    not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)
))]
fn set_mtimecmp(value: u64) {
    hermes_arch::shim_set_timer(value);
}

/// Asked of the firmware, by SBI's TIME extension, which also clears what's pending.
#[cfg(all(CONFIG_RISCV_S_MODE_EXTERNAL_SBI, not(CONFIG_RISCV_ISA_EXT_SSTC)))]
fn set_mtimecmp(value: u64) {
    hermes_arch::sbi::set_timer(value);
}

/// With Sstc, supervisor mode has a compare register of its own, against the same `time`, and setting
/// it raises or clears the pending interrupt by itself.
#[cfg(CONFIG_RISCV_ISA_EXT_SSTC)]
fn set_mtimecmp(value: u64) {
    // SAFETY: stimecmp is this mode's own, which the shim's menvcfg.STCE made it.
    unsafe { core::arch::asm!("csrw 0x14d, {}", in(reg) value, options(nomem, nostack)) };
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
        cycles_to_ticks(mtime(), FREQUENCY)
    }

    fn set_alarm(tick: u64) {
        set_mtimecmp(ticks_to_cycles(tick, FREQUENCY));
    }

    fn on_interrupt() {
        // Writing mtimecmp is what clears the interrupt, and the kernel always
        // programs the next alarm, but it mustn't re-fire if that comes later.
        set_mtimecmp(u64::MAX);
    }

    fn cycles() -> u64 {
        mtime()
    }

    fn frequency() -> u64 {
        FREQUENCY
    }
}
