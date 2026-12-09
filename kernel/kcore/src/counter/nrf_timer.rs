//! Nordic's TIMER as a counter, as Zephyr's `counter_nrfx_timer` has it: a count up from zero at 16 MHz over two
//! to the prescaler, in the width the part has, which on an nRF51 is 32 bits for TIMER0 and 16 for TIMER1 and
//! TIMER2. Its four compare registers each raise their own event when the count gets to them. CC3 is the wrap:
//! the top, with its short to CLEAR, as Zephyr's has it, as the part holds the count at CC3 for a tick and clears
//! it on the next, so that the count goes from 0 to the top. Its event is the wrap's callback. CC0 is the alarm;
//! the count is read by capturing it into CC1.
//!
//! QEMU's model clears in the same tick as the count gets to CC3, so there the top would never be seen and the
//! period would be a tick short. A node with `hermes,qemu-clears-on-compare` has CC3 one past the top instead,
//! or, for a top of the whole width, zero with no short, reached by going over: *model* of QEMU's, not the part.
//!
//! An alarm's compare is written as so many ticks on from the count, round the top. One that the count has
//! passed by the time it's written would wait for the next time round, so the count is looked at again after,
//! and a compare it's got past is moved on to just ahead of it, twice as far each time: such an alarm is late,
//! never early, as `Counter::set_alarm` allows. A compare of zero is never reached by counting, only by the
//! clear at the top, so it's taken as one.

use super::{CounterError, check_alarm};
use crate::regs::Regs;

pub const TASKS_START: usize = 0x000;
pub const TASKS_STOP: usize = 0x004;
pub const TASKS_CLEAR: usize = 0x00c;
pub const TASKS_CAPTURE0: usize = 0x040;
pub const EVENTS_COMPARE0: usize = 0x140;
pub const SHORTS: usize = 0x200;
pub const INTENSET: usize = 0x304;
pub const INTENCLR: usize = 0x308;
pub const MODE: usize = 0x504;
pub const BITMODE: usize = 0x508;
pub const PRESCALER: usize = 0x510;
pub const CC0: usize = 0x540;

pub const ALARM: usize = 0;
pub const READ: usize = 1;
pub const TOP: usize = 3;
pub const MODE_TIMER: u32 = 0;
/// BITMODE for 16, 8, 24 and 32 bits.
const BITMODES: [(u32, u32); 4] = [(16, 0), (8, 1), (24, 2), (32, 3)];
pub const BASE_FREQUENCY: u64 = 16_000_000;
/// How far past the count an alarm the count got to first is moved, at least: some microseconds' worth.
pub const MARGIN: u32 = 4;

const fn compare(channel: usize) -> usize {
    CC0 + 4 * channel
}

const fn event(channel: usize) -> usize {
    EVENTS_COMPARE0 + 4 * channel
}

const fn interrupt(channel: usize) -> u32 {
    1 << (16 + channel)
}

/// What an interrupt was for.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Events {
    pub wrapped: bool,
    pub alarm: bool,
}

pub struct NrfTimer<R> {
    regs: R,
    bits: u32,
    prescaler: u32,
    top: u32,
    alarm: bool,
    /// QEMU's same-tick clear, from the node's `hermes,qemu-clears-on-compare`.
    clears_on_compare: bool,
}

impl<R: Regs> NrfTimer<R> {
    /// A timer of `bits`, 8, 16, 24 or 32, counting at 16 MHz over two to `prescaler`, at most 9.
    pub const fn new(regs: R, bits: u32, prescaler: u32, clears_on_compare: bool) -> Self {
        assert!(prescaler <= 9, "the prescaler goes up to 9");
        assert!(matches!(bits, 8 | 16 | 24 | 32), "a timer is 8, 16, 24 or 32 bits");
        Self {
            regs,
            bits,
            prescaler,
            top: Self::most(bits),
            alarm: false,
            clears_on_compare,
        }
    }

    const fn most(bits: u32) -> u32 {
        if bits == 32 { u32::MAX } else { (1 << bits) - 1 }
    }

    pub fn max_top(&self) -> u32 {
        Self::most(self.bits)
    }

    pub fn frequency(&self) -> u64 {
        BASE_FREQUENCY >> self.prescaler
    }

    pub fn top(&self) -> u32 {
        self.top
    }

    /// Stopped, cleared, at its widest top, with nothing to interrupt for but the wrap.
    pub fn init(&mut self) {
        self.regs.write(TASKS_STOP, 1);
        self.regs.write(INTENCLR, u32::MAX);
        self.regs.write(MODE, MODE_TIMER);
        let mode = BITMODES
            .iter()
            .find(|(bits, _)| *bits == self.bits)
            .map_or(0, |(_, mode)| *mode);
        self.regs.write(BITMODE, mode);
        self.regs.write(PRESCALER, self.prescaler);
        self.apply_top(self.max_top());
        self.clear_event(TOP);
        self.clear_event(ALARM);
        self.regs.write(TASKS_CLEAR, 1);
        self.regs.write(INTENSET, interrupt(TOP));
        self.alarm = false;
    }

    /// CC3 and the short for a top, as the module says.
    fn apply_top(&mut self, top: u32) {
        self.top = top;
        if !self.clears_on_compare {
            self.regs.write(compare(TOP), top);
            self.regs.write(SHORTS, 1 << TOP);
        } else if top == self.max_top() {
            self.regs.write(SHORTS, 0);
            self.regs.write(compare(TOP), 0);
        } else {
            self.regs.write(compare(TOP), top + 1);
            self.regs.write(SHORTS, 1 << TOP);
        }
    }

    /// Clears an event and reads it back, so that a write still on its way can't let it be seen again.
    fn clear_event(&mut self, channel: usize) {
        self.regs.write(event(channel), 0);
        let _ = self.regs.read(event(channel));
    }

    pub fn start(&mut self) {
        self.regs.write(TASKS_START, 1);
    }

    /// A capture first, which the part doesn't need: QEMU's model works the count out only when it's looked at,
    /// and its STOP doesn't, so what's been counted since the last look would be lost.
    pub fn stop(&mut self) {
        let _ = self.read();
        self.regs.write(TASKS_STOP, 1);
    }

    pub fn read(&mut self) -> u32 {
        self.regs.write(TASKS_CAPTURE0 + 4 * READ, 1);
        self.regs.read(compare(READ))
    }

    /// Ticks from `from` to `to`, round the top.
    fn distance(&self, from: u32, to: u32) -> u64 {
        let period = u64::from(self.top) + 1;
        (u64::from(to) + period - u64::from(from)) % period
    }

    /// A new top, from zero. Refused while an alarm's set, as what it's counting to would change.
    pub fn set_top(&mut self, top: u64) -> Result<(), CounterError> {
        if self.alarm {
            return Err(CounterError::Busy);
        }
        if top == 0 || top > u64::from(self.max_top()) {
            return Err(CounterError::Invalid);
        }
        self.apply_top(top as u32);
        self.regs.write(TASKS_CLEAR, 1);
        self.clear_event(TOP);
        Ok(())
    }

    /// An alarm `ticks` from now, which is up to the top.
    pub fn set_alarm(&mut self, ticks: u64) -> Result<(), CounterError> {
        check_alarm(ticks, u64::from(self.top))?;
        if self.alarm {
            return Err(CounterError::Busy);
        }
        let period = u64::from(self.top) + 1;
        let mut base = self.read();
        let mut step = ticks;
        let mut margin = u64::from(MARGIN).min(u64::from(self.top));
        loop {
            let mut target = ((u64::from(base) + step) % period) as u32;
            if target == 0 {
                target = 1;
                step += 1;
            }
            // The compare first, then its event: one from the old compare mustn't stay to ring at once.
            self.regs.write(compare(ALARM), target);
            self.clear_event(ALARM);
            // The count has gone less far than the compare is from where it was: it hasn't got there.
            let later = self.read();
            if self.distance(base, later) < step {
                break;
            }
            base = later;
            step = margin;
            margin = (margin * 2).min(u64::from(self.top));
        }
        self.alarm = true;
        self.regs.write(INTENSET, interrupt(ALARM));
        Ok(())
    }

    pub fn cancel_alarm(&mut self) {
        self.regs.write(INTENCLR, interrupt(ALARM));
        self.clear_event(ALARM);
        self.alarm = false;
    }

    pub fn alarm_set(&self) -> bool {
        self.alarm
    }

    /// What's happened, with each event cleared. An alarm's event with no alarm set is what's left of a cancelled
    /// one, and nothing.
    pub fn take_events(&mut self) -> Events {
        let mut events = Events::default();
        if self.regs.read(event(TOP)) != 0 {
            self.clear_event(TOP);
            events.wrapped = true;
        }
        if self.regs.read(event(ALARM)) != 0 {
            self.clear_event(ALARM);
            if self.alarm {
                self.regs.write(INTENCLR, interrupt(ALARM));
                self.alarm = false;
                events.alarm = true;
            }
        }
        events
    }
}

#[cfg(test)]
mod tests;
