//! ARMv7-M SysTick, periodic at the tick rate. It's a 24-bit down counter, too short
//! for one-shot alarms, so ticks are counted in its interrupt.

use super::{TICK_HZ, Timer};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_dt::labels::systick as node;

const CSR: *mut u32 = node::REG_ADDR as *mut u32;
const RVR: *mut u32 = (node::REG_ADDR + 4) as *mut u32;
const CVR: *mut u32 = (node::REG_ADDR + 8) as *mut u32;
const CSR_ENABLE_TICKINT_CLKCPU: u32 = 0b111;
const SHPR3: *mut u32 = 0xe000_ed20 as *mut u32;
const SYSTICK_PRIORITY_SHIFT: u32 = 24;
const SYSTICK_PRIORITY: u32 = 0x40;

const RELOAD: u32 = (node::CLOCK_FREQUENCY as u64 / TICK_HZ) as u32 - 1;

/// Handled only with interrupts masked, so two halves are safe without CAS on u64.
static TICKS_LOW: AtomicU32 = AtomicU32::new(0);
static TICKS_HIGH: AtomicU32 = AtomicU32::new(0);
static LAST_CYCLES_LOW: AtomicU32 = AtomicU32::new(0);
static LAST_CYCLES_HIGH: AtomicU32 = AtomicU32::new(0);

pub struct SysTick;

impl SysTick {
    /// Clock cycles since `init`, from the ticks so far and how far into this one the counter is.
    /// Call with interrupts masked, or a tick could arrive partway through. One may be pending from
    /// before they were masked, or from while they have been, which the kernel hasn't counted yet. Never
    /// goes backwards, but masked for two ticks or more it falls behind real time until the next ticks.
    pub fn cycles() -> u64 {
        const ICSR: *const u32 = 0xe000_ed04 as *const u32;
        const ICSR_PENDSTSET: u32 = 1 << 26;
        // SAFETY: reading system control registers.
        let pending = || unsafe { ICSR.read_volatile() & ICSR_PENDSTSET != 0 };
        // A reload between looking at the flag and the counter would pair a new value with an old flag.
        let (was_pending, value) = loop {
            let before = pending();
            // SAFETY: as above.
            let value = unsafe { CVR.read_volatile() };
            if pending() == before {
                break (before, value);
            }
        };
        let period = u64::from(RELOAD) + 1;
        let ticks = Self::now() + u64::from(was_pending);
        let cycles = ticks * period + u64::from(RELOAD - value);
        // Going back can't be right, whatever the cause, and it has two. QEMU works out the counter
        // from the time and only sets the flag when it next gets round to the timer, so the counter
        // can reload well before the flag says so; on hardware the two change together. And masked for
        // more than a tick, the flag can't say how many went by. Whole periods are what's missing.
        let last =
            (LAST_CYCLES_HIGH.load(Ordering::Relaxed) as u64) << 32 | LAST_CYCLES_LOW.load(Ordering::Relaxed) as u64;
        let cycles = cycles + last.saturating_sub(cycles).div_ceil(period) * period;
        LAST_CYCLES_LOW.store(cycles as u32, Ordering::Relaxed);
        LAST_CYCLES_HIGH.store((cycles >> 32) as u32, Ordering::Relaxed);
        cycles
    }
}

impl Timer for SysTick {
    const LINE: u32 = crate::intc::nvic::TIMER_LINE;

    fn init() {
        // SAFETY: system control registers. SysTick must outrank PendSV, which stays
        // at the lowest priority.
        unsafe {
            SHPR3.write_volatile(SHPR3.read_volatile() & 0x00ff_ffff | SYSTICK_PRIORITY << SYSTICK_PRIORITY_SHIFT);
            RVR.write_volatile(RELOAD);
            CVR.write_volatile(0);
            CSR.write_volatile(CSR_ENABLE_TICKINT_CLKCPU);
        }
    }

    fn now() -> u64 {
        // The kernel calls this with interrupts masked.
        (TICKS_HIGH.load(Ordering::Relaxed) as u64) << 32 | TICKS_LOW.load(Ordering::Relaxed) as u64
    }

    fn set_alarm(_tick: u64) {}

    fn on_interrupt() {
        let low = TICKS_LOW.load(Ordering::Relaxed).wrapping_add(1);
        TICKS_LOW.store(low, Ordering::Relaxed);
        if low == 0 {
            TICKS_HIGH.store(TICKS_HIGH.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
        }
    }
}
