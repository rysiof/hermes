//! Nordic nRF51 TIMER, periodic at the tick rate, which is what's on a chip with no SysTick. Runs at
//! 1 MHz, restarting at the compare value, so that a late interrupt loses no time, if not two of them.

use super::{TICK_HZ, Timer};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_dt::chosen::timer as node;

const REGS: *mut u32 = node::REG_ADDR as *mut u32;

// Register offsets, in words.
const TASKS_START: usize = 0;
const EVENTS_COMPARE0: usize = 0x140 / 4;
const SHORTS: usize = 0x200 / 4;
const INTENSET: usize = 0x304 / 4;
const BITMODE: usize = 0x508 / 4;
const PRESCALER: usize = 0x510 / 4;
const CC0: usize = 0x540 / 4;

const SHORTS_COMPARE0_CLEAR: u32 = 1 << 0;
const INT_COMPARE0: u32 = 1 << 16;
const BITMODE_32: u32 = 3;
/// 16 MHz divided by 2 to this power.
const PRESCALER_1_MHZ: u32 = 4;
const COUNTS_PER_TICK: u32 = (1_000_000 / TICK_HZ) as u32;

/// Handled only with interrupts masked, so two halves are safe.
static TICKS_LOW: AtomicU32 = AtomicU32::new(0);
static TICKS_HIGH: AtomicU32 = AtomicU32::new(0);

fn write(register: usize, value: u32) {
    // SAFETY: this device's register block, from the devicetree.
    unsafe { REGS.add(register).write_volatile(value) };
}

pub struct NrfTimer;

impl Timer for NrfTimer {
    const LINE: u32 = node::IRQ;

    fn init() {
        write(BITMODE, BITMODE_32);
        write(PRESCALER, PRESCALER_1_MHZ);
        write(CC0, COUNTS_PER_TICK);
        write(SHORTS, SHORTS_COMPARE0_CLEAR);
        write(INTENSET, INT_COMPARE0);
        write(TASKS_START, 1);
    }

    fn now() -> u64 {
        // The kernel calls this with interrupts masked.
        u64::from(TICKS_HIGH.load(Ordering::Relaxed)) << 32 | u64::from(TICKS_LOW.load(Ordering::Relaxed))
    }

    fn set_alarm(_tick: u64) {}

    fn on_interrupt() {
        write(EVENTS_COMPARE0, 0);
        let low = TICKS_LOW.load(Ordering::Relaxed).wrapping_add(1);
        TICKS_LOW.store(low, Ordering::Relaxed);
        if low == 0 {
            TICKS_HIGH.store(TICKS_HIGH.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
        }
    }
}
