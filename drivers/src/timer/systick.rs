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

pub struct SysTick;

impl SysTick {
    /// Clock cycles since `init`, from the ticks so far and how far into this one the counter is.
    /// Call with interrupts masked, or a tick could arrive partway through. One may be pending from
    /// before they were masked, and at most one can be. Masked for two ticks, this falls behind.
    pub fn cycles() -> u64 {
        const ICSR: *const u32 = 0xe000_ed04 as *const u32;
        const ICSR_PENDSTSET: u32 = 1 << 26;
        // SAFETY: reading system control registers. The counter is read first, since after it the
        // pending flag says whether the reload that gave this value has been counted yet. It could
        // reload just after that read and before the flag, so that's looked for by the value too.
        let (value, pending) = unsafe { (CVR.read_volatile(), ICSR.read_volatile() & ICSR_PENDSTSET != 0) };
        let just_reloaded = pending && value > RELOAD / 2;
        let ticks = Self::now() + u64::from(just_reloaded);
        ticks * (u64::from(RELOAD) + 1) + u64::from(RELOAD - value)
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
