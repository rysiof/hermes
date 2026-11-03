//! Nordic nRF51 TIMER, which is what's on a chip with no SysTick, as the kernel's clock and a one-shot
//! alarm. It counts at 16 MHz for 32 bits and never stops: it's read by capturing it into CC[1], and
//! CC[0] is the alarm. It wraps every 268 seconds, and the wraps are counted, as no alarm is further
//! ahead than half of that.
//!
//! QEMU's model throws away what's left of a count each time the counter is touched, so on QEMU this
//! clock runs slow by half a count, on average, each time it's read: why it counts as fast as it can.

use super::{Timer, cycles_to_ticks, ticks_to_cycles};
use crate::shared::IrqCell;
use hermes_dt::chosen::timer as node;
use hermes_kcore::clock::Extend32;

const REGS: *mut u32 = node::REG_ADDR as *mut u32;

// Register offsets, in words.
const TASKS_START: usize = 0;
const TASKS_STOP: usize = 1;
const TASKS_CLEAR: usize = 0x00c / 4;
const TASKS_CAPTURE1: usize = 0x044 / 4;
const EVENTS_COMPARE0: usize = 0x140 / 4;
const SHORTS: usize = 0x200 / 4;
const INTENSET: usize = 0x304 / 4;
const MODE: usize = 0x504 / 4;
const BITMODE: usize = 0x508 / 4;
const PRESCALER: usize = 0x510 / 4;
const CC0: usize = 0x540 / 4;
const CC1: usize = 0x544 / 4;

const INT_COMPARE0: u32 = 1 << 16;
const MODE_TIMER: u32 = 0;
const BITMODE_32: u32 = 3;
/// 16 MHz divided by 2 to this power.
const PRESCALER_16_MHZ: u32 = 0;
const FREQUENCY: u64 = 16_000_000;
/// The furthest ahead an alarm goes, so that no wrap is missed and no compare can look just passed.
const LONGEST_WAIT: u32 = 1 << 31;
/// The least that's any use, as the counter moves on while the compare is written: 4 microseconds.
const SHORTEST_WAIT: u32 = 64;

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
    write(TASKS_CAPTURE1, 1);
    read(CC1)
}

/// An event when the counter reaches `compare`, which it hasn't by the time this returns: a match just
/// missed wouldn't come round again for 268 seconds.
fn set_compare(mut compare: u32) {
    let mut margin = SHORTEST_WAIT;
    loop {
        write(CC0, compare);
        let ahead = compare.wrapping_sub(count());
        if ahead != 0 && ahead <= LONGEST_WAIT {
            return;
        }
        compare = count().wrapping_add(margin);
        margin = margin.saturating_mul(2);
    }
}

static CLOCK: IrqCell<Extend32> = IrqCell::new(Extend32::new());

pub struct NrfTimer;

impl Timer for NrfTimer {
    const LINE: u32 = node::IRQ;

    fn init() {
        write(TASKS_STOP, 1);
        write(MODE, MODE_TIMER);
        write(BITMODE, BITMODE_32);
        write(PRESCALER, PRESCALER_16_MHZ);
        write(SHORTS, 0);
        write(TASKS_CLEAR, 1);
        write(CC0, LONGEST_WAIT);
        write(EVENTS_COMPARE0, 0);
        write(INTENSET, INT_COMPARE0);
        write(TASKS_START, 1);
    }

    fn now() -> u64 {
        cycles_to_ticks(Self::cycles(), FREQUENCY)
    }

    fn set_alarm(tick: u64) {
        let target = ticks_to_cycles(tick, FREQUENCY);
        CLOCK.with(|clock| {
            let now = clock.update(count());
            let wait = target
                .saturating_sub(now)
                .clamp(u64::from(SHORTEST_WAIT), u64::from(LONGEST_WAIT));
            set_compare((now as u32).wrapping_add(wait as u32));
        });
    }

    /// The event stays, and so does the interrupt, until it's cleared. The kernel sets the next alarm,
    /// and if there's none, this one's only so that a wrap is seen.
    fn on_interrupt() {
        write(EVENTS_COMPARE0, 0);
        CLOCK.with(|clock| {
            let now = clock.update(count());
            set_compare((now as u32).wrapping_add(LONGEST_WAIT));
        });
    }

    fn cycles() -> u64 {
        CLOCK.with(|clock| clock.update(count()))
    }

    fn frequency() -> u64 {
        FREQUENCY
    }
}
