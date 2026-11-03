//! The global timer of a Cortex-A9 MPCore, as a one-shot alarm: a 64-bit counter and a comparator,
//! which has what a tickless kernel wants, unlike the private timer's 32-bit countdown, or an SP804's.
//!
//! An event is due once the counter is at or past the comparator, so an alarm already passed fires
//! at once. That's so from revision r2p0 of the A9, and on QEMU. Before it the two had to be equal.

use super::{Timer, cycles_to_ticks, ticks_to_cycles};
use hermes_dt::chosen::timer as node;

const COUNTER_LOW: usize = node::REG_ADDR;
const COUNTER_HIGH: usize = node::REG_ADDR + 0x4;
const CONTROL: usize = node::REG_ADDR + 0x8;
const STATUS: usize = node::REG_ADDR + 0xc;
const COMPARE_LOW: usize = node::REG_ADDR + 0x10;
const COMPARE_HIGH: usize = node::REG_ADDR + 0x14;

const CONTROL_TIMER: u32 = 1 << 0;
const CONTROL_COMPARE: u32 = 1 << 1;
const CONTROL_IRQ: u32 = 1 << 2;
const STATUS_EVENT: u32 = 1;

const FREQUENCY: u64 = node::CLOCK_FREQUENCY as u64;

fn read(addr: usize) -> u32 {
    // SAFETY: only called with this timer's registers from the devicetree.
    unsafe { (addr as *const u32).read_volatile() }
}

fn write(addr: usize, value: u32) {
    // SAFETY: only called with this timer's registers from the devicetree.
    unsafe { (addr as *mut u32).write_volatile(value) }
}

/// The two halves can't be read in one go, so this goes until the high half stays the same.
fn counter() -> u64 {
    loop {
        let high = read(COUNTER_HIGH);
        let low = read(COUNTER_LOW);
        if read(COUNTER_HIGH) == high {
            return u64::from(high) << 32 | u64::from(low);
        }
    }
}

pub struct GlobalTimer;

impl Timer for GlobalTimer {
    const LINE: u32 = node::IRQ;

    fn init() {
        // It might be running already, but counts up from wherever it's got to, so only the
        // comparator needs a known state.
        write(CONTROL, CONTROL_TIMER);
        write(STATUS, STATUS_EVENT);
    }

    fn now() -> u64 {
        cycles_to_ticks(counter(), FREQUENCY)
    }

    fn set_alarm(tick: u64) {
        let compare = ticks_to_cycles(tick, FREQUENCY);
        // The comparator is off while its halves change, or it could match halfway through.
        write(CONTROL, CONTROL_TIMER);
        write(COMPARE_LOW, compare as u32);
        write(COMPARE_HIGH, (compare >> 32) as u32);
        write(CONTROL, CONTROL_TIMER | CONTROL_COMPARE | CONTROL_IRQ);
    }

    fn on_interrupt() {
        // The event stays until it's cleared, which has to be after the comparator's off, or
        // being past it would only set it again.
        write(CONTROL, CONTROL_TIMER);
        write(STATUS, STATUS_EVENT);
    }

    fn cycles() -> u64 {
        counter()
    }

    fn frequency() -> u64 {
        FREQUENCY
    }
}
