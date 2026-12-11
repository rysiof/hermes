//! Measuring in CPU cycles, after Zephyr's `subsys/timing`, finer than the kernel's ticks allow.
//!
//! ```ignore
//! let watch = Stopwatch::start();
//! do_the_thing();
//! println!("{} cycles, {} ns", watch.cycles(), watch.nanoseconds());
//! ```
//!
//! | Board | Counts | Width |
//! |---|---|---|
//! | `qemu_arm64` | `cntpct_el0`, the generic timer | 64 |
//! | `qemu_riscv64`, `qemu_riscv32` | `mcycle`, which QEMU drives from the host's clock | 64, 32 |
//! | `qemu_x86_64` | `rdtsc` | 64 |
//! | `qemu_cortex_m3` | The DWT's `CYCCNT` where there is one. QEMU has none, so the SysTick timer: ticks so far and how far into this one, a `SysTick` clock cycle each | 32, or 64 |
//! | `qemu_cortex_a7`, `qemu_cortex_a15`, `qemu_cortex_r52` | `CNTPCT`, the generic timer | 32, a word at a time |
//! | `qemu_cortex_a9` | The global timer | 32, a word at a time |
//! | `native_sim` | Simulator steps, which have nothing to do with real cycles | 64 |
//!
//! The frequency isn't known in advance on most of these, and under QEMU it means little, so
//! [`frequency`] measures it against the kernel's clock the first time it's asked. That takes
//! `CALIBRATION_MS` of spinning, which is why it's only done when asked for. Differences in cycles need
//! no frequency, and can be taken in an interrupt handler or with interrupts masked. A counter of 32
//! bits copes with one wrap between two readings, and that's seconds, not hours.

use crate::{Arch, Cpu};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_drivers::timer::TICK_HZ;
use hermes_kcore::timing;

const CALIBRATION_MS: u64 = 10;

#[cfg(CONFIG_TIMER_SYSTICK)]
mod source {
    use super::*;
    use crate::lock::KernelGuard;
    use core::sync::atomic::AtomicU8;
    use hermes_drivers::timer::{SysTimer, Timer};

    const UNKNOWN: u8 = 0;
    const CYCLE_COUNTER: u8 = 1;
    const SYSTICK: u8 = 2;

    static WHICH: AtomicU8 = AtomicU8::new(UNKNOWN);

    /// There's a counter if it moves: on QEMU's M3 it reads as zero, with no fault.
    fn which() -> u8 {
        match WHICH.load(Ordering::Relaxed) {
            UNKNOWN => {
                let first = Cpu::cycle_count();
                for _ in 0..100 {
                    core::hint::spin_loop();
                }
                let which = if Cpu::cycle_count() != first {
                    CYCLE_COUNTER
                } else {
                    SYSTICK
                };
                WHICH.store(which, Ordering::Relaxed);
                which
            }
            which => which,
        }
    }

    pub(super) fn counter() -> u64 {
        if which() == CYCLE_COUNTER {
            Cpu::cycle_count()
        } else {
            let _guard = KernelGuard::lock();
            SysTimer::cycles()
        }
    }

    pub(super) fn bits() -> u32 {
        if which() == CYCLE_COUNTER { 32 } else { 64 }
    }
}

#[cfg(not(CONFIG_TIMER_SYSTICK))]
mod source {
    use super::*;

    pub(super) fn counter() -> u64 {
        Cpu::cycle_count()
    }

    pub(super) const fn bits() -> u32 {
        // RISC-V's 32-bit port only reads the bottom half.
        usize::BITS
    }
}

/// A reading of the counter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reading(u64);

/// Reads the counter.
pub fn counter() -> Reading {
    Reading(source::counter())
}

/// The bottom of a reading, for when a difference is all that's wanted, in fewer bytes.
#[cfg(all(CONFIG_TRACING, not(CONFIG_TRACING_CTF)))]
pub(crate) fn counter_low() -> u32 {
    source::counter() as u32
}

/// The counter as a bare number, and a mask of the bits it has.
#[cfg(any(CONFIG_THREAD_RUNTIME_STATS, CONFIG_I2S))]
pub(crate) fn counter_masked() -> (u64, u64) {
    let bits = source::bits();
    let mask = if bits >= 64 { u64::MAX } else { (1 << bits) - 1 };
    (source::counter(), mask)
}

/// How many cycles went by between two readings, the earlier first.
pub fn cycles_between(start: Reading, end: Reading) -> u64 {
    timing::elapsed(start.0, end.0, source::bits())
}

/// Frequency in kHz at most 4 THz, as a 32-bit atomic is what all boards have.
static KHZ: AtomicU32 = AtomicU32::new(0);

/// How fast the counter goes, in Hz, found by watching it against the kernel's clock, which takes a
/// while the first time, and needs interrupts on. From an interrupt handler this is zero until
/// something else has asked. At kHz resolution, which is all a 10 ms measurement is good for.
pub fn frequency() -> u64 {
    let known = KHZ.load(Ordering::Relaxed);
    if known != 0 || crate::irq::in_isr() {
        return u64::from(known) * 1000;
    }
    let ticks = crate::time::millis_to_ticks(CALIBRATION_MS).max(1);
    // Starting on a tick, so that a fraction of one isn't what's being measured.
    let first = crate::time::now();
    while crate::time::now() == first {
        core::hint::spin_loop();
    }
    let start_tick = crate::time::now();
    let start = counter();
    while crate::time::now() < start_tick + ticks {
        core::hint::spin_loop();
    }
    let elapsed_ticks = crate::time::now() - start_tick;
    let cycles = cycles_between(start, counter());
    let hz = timing::frequency(cycles, elapsed_ticks, TICK_HZ);
    KHZ.store((hz / 1000) as u32, Ordering::Relaxed);
    hz / 1000 * 1000
}

/// How long that many cycles are, or zero if the frequency isn't known yet.
pub fn cycles_to_nanoseconds(cycles: u64) -> u64 {
    timing::to_nanoseconds(cycles, frequency())
}

/// A reading to measure from.
#[derive(Clone, Copy, Debug)]
pub struct Stopwatch(Reading);

impl Stopwatch {
    pub fn start() -> Self {
        Self(counter())
    }

    /// Cycles since it started.
    pub fn cycles(&self) -> u64 {
        cycles_between(self.0, counter())
    }

    /// Nanoseconds since it started. As [`cycles_to_nanoseconds`], the first call on a board takes a
    /// while longer than it says.
    pub fn nanoseconds(&self) -> u64 {
        let cycles = self.cycles();
        cycles_to_nanoseconds(cycles)
    }
}
