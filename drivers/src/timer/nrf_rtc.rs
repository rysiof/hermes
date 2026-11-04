//! Nordic's RTC as the system timer, as Zephyr's `nrf_rtc_timer` has RTC1 on every nRF52: a 24-bit counter of
//! the 32768 Hz low-frequency clock, which runs in every sleep but System OFF, with CC[0] as the alarm. The
//! counter is read straight from COUNTER, and its wraps, every 512 seconds, are counted, as no alarm is
//! further ahead than half of one.
//!
//! A compare only fires on a match from then on, and the product specification says writing a CC of N+1
//! while the counter's at N may not fire at all: an alarm is never set closer than that.

use super::{Timer, cycles_to_ticks, ticks_to_cycles};
use crate::shared::IrqCell;
use hermes_dt::chosen::timer as node;
use hermes_kcore::clock::{Extend32, compare_will_fire};

const REGS: *mut u32 = node::REG_ADDR as *mut u32;

// Register offsets, in words.
const TASKS_START: usize = 0;
const TASKS_STOP: usize = 1;
const TASKS_CLEAR: usize = 2;
const EVENTS_COMPARE0: usize = 0x140 / 4;
const INTENSET: usize = 0x304 / 4;
const INTENCLR: usize = 0x308 / 4;
const EVTENSET: usize = 0x344 / 4;
const COUNTER: usize = 0x504 / 4;
const PRESCALER: usize = 0x508 / 4;
const CC0: usize = 0x540 / 4;

const INT_COMPARE0: u32 = 1 << 16;
const INT_ALL: u32 = 0x000f_0003;
const COUNTER_BITS: u32 = 24;
const COUNTER_MASK: u32 = (1 << COUNTER_BITS) - 1;
/// The low-frequency clock divided by this plus 1.
const PRESCALER_NONE: u32 = 0;
const FREQUENCY: u64 = node::CLOCK_FREQUENCY as u64;
/// The furthest ahead an alarm goes, so that no wrap is missed and no compare can look just passed.
const LONGEST_WAIT: u32 = 1 << (COUNTER_BITS - 1);
/// The nearest a compare can be and be sure to fire: N+2, while the counter's at N.
const SHORTEST_WAIT: u32 = 2;

fn write(register: usize, value: u32) {
    // SAFETY: this device's register block, from the devicetree.
    unsafe { REGS.add(register).write_volatile(value) };
}

fn read(register: usize) -> u32 {
    // SAFETY: as in `write`.
    unsafe { REGS.add(register).read_volatile() }
}

/// What the counter says now.
fn count() -> u32 {
    read(COUNTER) & COUNTER_MASK
}

/// A compare event when the counter reaches `compare`, which it hasn't by the time this returns, by at least
/// the two counts that make it sure.
fn set_compare(mut compare: u32) {
    let mut margin = SHORTEST_WAIT;
    loop {
        write(CC0, compare & COUNTER_MASK);
        if compare_will_fire(compare, count(), COUNTER_BITS, SHORTEST_WAIT, LONGEST_WAIT) {
            return;
        }
        compare = count().wrapping_add(margin);
        margin = margin.saturating_mul(2).min(LONGEST_WAIT);
    }
}

static CLOCK: IrqCell<Extend32> = IrqCell::new(Extend32::new());

fn extended(clock: &mut Extend32) -> u64 {
    clock.update_narrow(count(), COUNTER_BITS)
}

pub struct NrfRtc;

impl Timer for NrfRtc {
    const LINE: u32 = node::IRQ;

    fn init() {
        crate::soc::nrf::lfclk_start();
        write(TASKS_STOP, 1);
        write(INTENCLR, INT_ALL);
        write(PRESCALER, PRESCALER_NONE);
        write(TASKS_CLEAR, 1);
        write(CC0, LONGEST_WAIT);
        write(EVENTS_COMPARE0, 0);
        write(EVTENSET, INT_COMPARE0);
        write(INTENSET, INT_COMPARE0);
        write(TASKS_START, 1);
    }

    fn now() -> u64 {
        cycles_to_ticks(Self::cycles(), FREQUENCY)
    }

    fn set_alarm(tick: u64) {
        let target = ticks_to_cycles(tick, FREQUENCY);
        CLOCK.with(|clock| {
            let now = extended(clock);
            let wait = target
                .saturating_sub(now)
                .clamp(u64::from(SHORTEST_WAIT), u64::from(LONGEST_WAIT));
            set_compare((now as u32).wrapping_add(wait as u32));
        });
    }

    /// The event stays, and so does the interrupt, until it's cleared. The kernel sets the next alarm, and if
    /// there's none, this one's only so that a wrap is seen.
    fn on_interrupt() {
        write(EVENTS_COMPARE0, 0);
        CLOCK.with(|clock| {
            let now = extended(clock);
            set_compare((now as u32).wrapping_add(LONGEST_WAIT));
        });
    }

    fn cycles() -> u64 {
        CLOCK.with(extended)
    }

    fn frequency() -> u64 {
        FREQUENCY
    }
}
