//! An Xtensa CPU's CCOUNT and CCOMPARE0 registers, as a one-shot alarm. The count is 32 bits, and wraps in a few
//! minutes, so this keeps the rest of it, and always has an interrupt coming in time.

use super::{Timer, cycles_to_ticks, ticks_to_cycles};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use hermes_arch::Cpu;
use hermes_arch_api::Arch;
use hermes_dt::chosen::timer as node;

const FREQUENCY: u64 = node::CLOCK_FREQUENCY as u64;
/// The furthest ahead an alarm goes, so nothing can miss the count wrapping, and its compare can't be
/// taken to have just passed.
const LONGEST_WAIT: u32 = 1 << 31;
/// The least that's any use: the count moves on while the register's being written.
const SHORTEST_WAIT: u32 = 16;

static LAST_COUNT: AtomicU32 = AtomicU32::new(0);
static WRAPS: AtomicU32 = AtomicU32::new(0);

fn cycles() -> u64 {
    let key = Cpu::irq_lock();
    let count = hermes_arch::ccount();
    if count < LAST_COUNT.load(Relaxed) {
        WRAPS.fetch_add(1, Relaxed);
    }
    LAST_COUNT.store(count, Relaxed);
    let wraps = WRAPS.load(Relaxed);
    Cpu::irq_unlock(key);
    (wraps as u64) << 32 | count as u64
}

/// An interrupt when the count reaches `compare`, which it hasn't by the time this returns: a match
/// that's just been missed wouldn't come round again for 4 billion cycles.
fn set_compare(mut compare: u32) {
    let mut margin = SHORTEST_WAIT;
    loop {
        hermes_arch::set_ccompare(compare);
        let ahead = compare.wrapping_sub(hermes_arch::ccount());
        if ahead != 0 && ahead <= LONGEST_WAIT {
            return;
        }
        compare = hermes_arch::ccount().wrapping_add(margin);
        margin = margin.saturating_mul(2);
    }
}

pub struct XtensaCcountTimer;

impl Timer for XtensaCcountTimer {
    const LINE: u32 = 6;

    fn init() {
        hermes_arch::set_ccount(0);
        set_compare(LONGEST_WAIT);
    }

    fn now() -> u64 {
        cycles_to_ticks(cycles(), FREQUENCY)
    }

    fn set_alarm(tick: u64) {
        let target = ticks_to_cycles(tick, FREQUENCY);
        let now = cycles();
        let wait = target.saturating_sub(now);
        set_compare((now as u32).wrapping_add(wait.clamp(SHORTEST_WAIT as u64, LONGEST_WAIT as u64) as u32));
    }

    /// Writing the compare register is what clears the interrupt. The kernel programs the next alarm,
    /// and if there's none, this one's only for noticing the count wrap.
    fn on_interrupt() {
        cycles();
        set_compare(hermes_arch::ccount().wrapping_add(LONGEST_WAIT));
    }

    fn cycles() -> u64 {
        cycles()
    }

    fn frequency() -> u64 {
        FREQUENCY
    }
}
