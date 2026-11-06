//! A timer's counts and the kernel's ticks in terms of each other, and the arithmetic of counters that
//! can't tell the time by themselves: a down counter that reloads itself, as SysTick is, and one of 32
//! bits that wraps.
//!
//! Every conversion here is exact, whatever the two rates, so a clock at 32,768 Hz keeps time at
//! 1,000 ticks a second, and a deadline is never early for having been rounded.

/// `value` counts of a clock at `from` Hz, as counts of one at `to` Hz, rounded down. Saturates.
pub const fn scale_down(value: u64, from: u64, to: u64) -> u64 {
    scale(value, from, to, false)
}

/// As [`scale_down`], rounded up: a deadline converted this way is never early.
pub const fn scale_up(value: u64, from: u64, to: u64) -> u64 {
    scale(value, from, to, true)
}

const fn scale(value: u64, from: u64, to: u64, up: bool) -> u64 {
    if from == 0 {
        return u64::MAX;
    }
    if from == to {
        return value;
    }
    // Whole multiples first, so that the common rates cost one division, and the rest without a
    // product of 128 bits unless it needs one.
    if from.is_multiple_of(to) {
        let ratio = from / to;
        return if up { value.div_ceil(ratio) } else { value / ratio };
    }
    if to.is_multiple_of(from) {
        return value.saturating_mul(to / from);
    }
    let whole = (value / from).saturating_mul(to);
    let rest = value % from;
    let part = match rest.checked_mul(to) {
        Some(product) => {
            if up {
                product.div_ceil(from)
            } else {
                product / from
            }
        }
        None => {
            let product = rest as u128 * to as u128;
            let part = if up {
                product.div_ceil(from as u128)
            } else {
                product / from as u128
            };
            part as u64
        }
    };
    whole.saturating_add(part)
}

/// What a counter that counts down to zero and reloads itself has to offer, as SysTick does.
pub trait DownCounter {
    /// Counts left before it next reaches zero.
    fn value(&mut self) -> u32;
    /// Whether it has reached zero since this was last asked, which asking clears.
    fn take_wrapped(&mut self) -> bool;
    /// The length of the period after the one it's in, which it takes on at its next reload.
    fn set_next(&mut self, period: u32);
    /// Starts it again from the top of a period this long, and every period after it as long. Returns
    /// once it's counting, which on SysTick takes a count.
    fn restart(&mut self, period: u32);
}

/// A [`DownCounter`] made into a clock that counts up for 64 bits, and an alarm.
///
/// Its interrupt comes at each reload. The length of the period it's in can't be changed except by
/// starting it again, which loses the few counts a restart takes, but the length of the next one can,
/// for nothing. So an alarm at the coming reload changes nothing, one after it sets the length of the
/// next period, and only one before it restarts the counter. Whichever it was, the period after the
/// alarm is set to the interval between the last two alarms asked for, so a periodic tick settles into
/// reloading by itself, as SysTick does in a kernel that isn't tickless.
///
/// Read with interrupts masked, and at least once a period, which the interrupt at each reload sees
/// to. Masked for longer, it falls behind by whole periods, as Zephyr's driver does.
#[derive(Debug)]
pub struct Reloading {
    /// Counts from the start to the beginning of the period it's in.
    start: u64,
    /// That period's length.
    period: u32,
    /// The next one's.
    next: u32,
    /// The last alarm asked for.
    alarm: u64,
    /// The interval between the last two different ones, as a guess at the next.
    interval: u64,
}

impl Reloading {
    /// For a counter started with periods this long.
    pub const fn new(period: u32) -> Self {
        Self {
            start: 0,
            period,
            next: period,
            alarm: u64::MAX,
            interval: period as u64,
        }
    }

    /// Counts since the counter started.
    pub fn now(&mut self, counter: &mut impl DownCounter) -> u64 {
        let before = counter.value();
        let flagged = counter.take_wrapped();
        let mut after = counter.value();
        // The flag says it reloaded before it was looked at, and going up says it did since.
        if flagged || after > before {
            self.start += u64::from(self.period);
            self.period = self.next;
            if !flagged {
                // The reload between looking at the flag and the counter set it again.
                after = self.clear_counted_flag(counter, after);
            }
        }
        // Past zero and not yet reloaded, which is a count on hardware and longer on QEMU, it reads
        // as the end of the period until it does.
        let into = (self.period - 1).saturating_sub(after);
        self.start + u64::from(into)
    }

    /// Asks for an interrupt at `at`, in counts, or soon after. Periods are kept from `shortest` to
    /// `longest` counts, as one too short could come and go while being set, and the counter has a
    /// width. An `at` already passed is an interrupt in `shortest`.
    pub fn set_alarm(&mut self, counter: &mut impl DownCounter, at: u64, shortest: u32, longest: u32) {
        if at != self.alarm {
            if at > self.alarm {
                self.interval = at - self.alarm;
            }
            self.alarm = at;
        }
        // Each try that can't tell what the counter did starts from what it can, so it's rare to need
        // a second, and a third would take a reload held up three times running.
        for _ in 0..3 {
            if self.try_alarm(counter, at, shortest, longest) {
                return;
            }
        }
    }

    /// One go at [`Reloading::set_alarm`], which says whether it knows the alarm's set.
    fn try_alarm(&mut self, counter: &mut impl DownCounter, at: u64, shortest: u32, longest: u32) -> bool {
        let clamp = |counts: u64| counts.clamp(u64::from(shortest), u64::from(longest)) as u32;
        let now = self.now(counter);
        let end = self.next_reload();
        let next = if at > end {
            clamp(at - end)
        } else if at == end {
            clamp(self.interval)
        } else {
            let wait = clamp(at.saturating_sub(now));
            // Only starting again can make it sooner than the reload that's coming anyway, if that.
            if now + u64::from(wait) >= end {
                return true;
            }
            counter.restart(wait);
            self.start = now;
            self.period = wait;
            self.next = wait;
            clamp(self.interval)
        };
        if next == self.next {
            return true;
        }
        counter.set_next(next);
        let before = counter.value();
        let flagged = counter.take_wrapped();
        let after = counter.value();
        if !flagged && after <= before {
            self.next = next;
            return true;
        }
        if flagged && after > before {
            // Twice at least, as it was held up for longer than a period, and the second may have
            // taken either length. Nothing's known for sure past the reading before the write, so it
            // starts again from there, behind by the hold-up, which is better than ahead.
            let wait = clamp(at.saturating_sub(now));
            counter.restart(wait);
            self.start = now;
            self.period = wait;
            self.next = wait;
            return false;
        }
        if !flagged {
            counter.take_wrapped();
        }
        // It reloaded about when the length was written, so it took the old length or the new.
        // Whichever has the least time gone since the reload is right, unless the write was held up
        // for longer than they differ by. Either way it's the new one from here on, and the alarm
        // is set again from what's now known.
        let since = |length: u32| (length - 1).checked_sub(after);
        let length = match (since(self.next), since(next)) {
            (Some(old), Some(new)) if new < old => next,
            (Some(_), _) => self.next,
            _ => next,
        };
        self.start += u64::from(self.period);
        self.period = length;
        self.next = next;
        false
    }

    /// Clears the flag of a reload that's been counted, as the counter going up from `after`, its
    /// last reading, has it, and says what it reads now. Held up for a period or more between that
    /// reading and the clearing, as a host can hold QEMU up, the next reload comes first, and its
    /// flag would go with this one's: the clock would have one period fewer than the counter, and go
    /// back by it from what was read with `after`. (Setting an alarm clears a flag the same way, but
    /// reads nothing before the clearing that a period lost would take it back from: only behind, by
    /// no more than the hold-up.) So the counter's looked at again, and gone up is another reload,
    /// counted here whether its flag went or is still to be cleared. Two or more in that time are
    /// one, which the clock falls behind by, as it does by any it doesn't see.
    fn clear_counted_flag(&mut self, counter: &mut impl DownCounter, mut after: u32) -> u32 {
        loop {
            counter.take_wrapped();
            let again = counter.value();
            if again <= after {
                return again;
            }
            self.start += u64::from(self.period);
            self.period = self.next;
            after = again;
        }
    }

    /// When the coming reload is, in counts.
    pub const fn next_reload(&self) -> u64 {
        self.start + self.period as u64
    }
}

/// A counter of 32 bits, extended to 64 by counting its wraps. It has to be looked at at least once
/// each wrap, which an alarm no further ahead than half of one sees to.
#[derive(Clone, Copy, Debug, Default)]
pub struct Extend32 {
    last: u32,
    wraps: u32,
}

impl Extend32 {
    pub const fn new() -> Self {
        Self { last: 0, wraps: 0 }
    }

    /// The whole count, from a reading of the counter.
    pub fn update(&mut self, count: u32) -> u64 {
        if count < self.last {
            self.wraps = self.wraps.wrapping_add(1);
        }
        self.last = count;
        u64::from(self.wraps) << 32 | u64::from(count)
    }

    /// The whole count of a counter only `bits` wide, as nRF's 24-bit RTC: its value as the top of 32,
    /// so that its wraps are a 32-bit counter's. The same counter has to be given the same `bits` each time.
    pub fn update_narrow(&mut self, count: u32, bits: u32) -> u64 {
        let shift = 32 - bits;
        self.update(count << shift) >> shift
    }
}

/// How far a compare at `compare` is ahead of a counter at `now` that's `bits` wide and wraps.
pub const fn compare_ahead(compare: u32, now: u32, bits: u32) -> u32 {
    let mask = if bits >= 32 { u32::MAX } else { (1 << bits) - 1 };
    compare.wrapping_sub(now) & mask
}

/// Whether a compare at `compare` is sure to fire, on a counter at `now` that's `bits` wide and fires only on
/// a match, as nRF's RTC: not nearer than `shortest`, as a match that close can be missed while the compare's
/// written, nor further than `longest`, as one that far is really behind, and the counter has passed it.
pub const fn compare_will_fire(compare: u32, now: u32, bits: u32, shortest: u32, longest: u32) -> bool {
    let ahead = compare_ahead(compare, now, bits);
    ahead >= shortest && ahead <= longest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    #[test]
    fn conversions_are_exact_at_any_rates() {
        assert_eq!(scale_down(25_000, 25_000_000, 1000), 1);
        assert_eq!(scale_down(24_999, 25_000_000, 1000), 0);
        assert_eq!(scale_up(24_999, 25_000_000, 1000), 1);
        assert_eq!(scale_up(1, 1000, 1_000_000), 1000);
        // A 32,768 Hz clock, which 1000 doesn't divide.
        assert_eq!(scale_down(32_768, 32_768, 1000), 1000);
        assert_eq!(scale_down(32_768 * 3600, 32_768, 1000), 3_600_000);
        assert_eq!(scale_up(1, 1000, 32_768), 33);
        assert_eq!(scale_down(1, 1000, 32_768), 32);
        assert_eq!(scale_up(0, 7, 3), 0);
        assert_eq!(scale_down(u64::MAX, 1, 1000), u64::MAX);
        assert_eq!(scale_up(u64::MAX, 3, 7), u64::MAX);
        assert_eq!(scale_down(5, 0, 1), u64::MAX);
    }

    #[test]
    fn rounding_agrees_with_wide_arithmetic() {
        let mut rng = Rng::new(7);
        for _ in 0..20_000 {
            let from = 1 + rng.below(5_000_000_000);
            let to = 1 + rng.below(5_000_000_000);
            let value = rng.next() >> rng.below(64);
            let exact = value as u128 * to as u128;
            let down = (exact / from as u128).min(u64::MAX as u128) as u64;
            let up = exact.div_ceil(from as u128).min(u64::MAX as u128) as u64;
            assert_eq!(scale_down(value, from, to), down, "{value} {from} {to}");
            assert_eq!(scale_up(value, from, to), up, "{value} {from} {to}");
        }
    }

    #[test]
    fn a_deadline_there_and_back_is_never_early() {
        let mut rng = Rng::new(3);
        for _ in 0..20_000 {
            let hz = 1 + rng.below(2_000_000);
            let freq = 1 + rng.below(3_000_000_000);
            let ticks = rng.below(1 << 40);
            let counts = scale_up(ticks, hz, freq);
            assert!(scale_down(counts, freq, hz) >= ticks);
        }
    }

    #[test]
    fn a_32_bit_counter_extends() {
        let mut clock = Extend32::new();
        assert_eq!(clock.update(5), 5);
        assert_eq!(clock.update(u32::MAX), u64::from(u32::MAX));
        assert_eq!(clock.update(3), (1 << 32) + 3);
        assert_eq!(clock.update(3), (1 << 32) + 3);
        assert_eq!(clock.update(2), (2 << 32) + 2);
    }

    #[test]
    fn a_24_bit_counter_extends_by_its_own_wraps() {
        let mut clock = Extend32::new();
        assert_eq!(clock.update_narrow(5, 24), 5);
        assert_eq!(clock.update_narrow(0xff_ffff, 24), 0xff_ffff);
        assert_eq!(clock.update_narrow(3, 24), (1 << 24) + 3);
        assert_eq!(clock.update_narrow(3, 24), (1 << 24) + 3);
        assert_eq!(clock.update_narrow(0x80_0000, 24), (1 << 24) + 0x80_0000);
        assert_eq!(clock.update_narrow(1, 24), (2 << 24) + 1);
    }

    #[test]
    fn a_match_compare_fires_only_far_enough_ahead() {
        // nRF's RTC: N+2 while the counter's at N is the nearest that's sure, half a wrap the furthest.
        let (bits, shortest, longest) = (24, 2, 1 << 23);
        assert!(!compare_will_fire(100, 100, bits, shortest, longest));
        assert!(!compare_will_fire(101, 100, bits, shortest, longest));
        assert!(compare_will_fire(102, 100, bits, shortest, longest));
        assert!(compare_will_fire(100 + (1 << 23), 100, bits, shortest, longest));
        assert!(!compare_will_fire(101 + (1 << 23), 100, bits, shortest, longest));
        // Behind, by one: that's a whole wrap ahead, which never comes in time.
        assert!(!compare_will_fire(99, 100, bits, shortest, longest));
        // Across the wrap, and with bits above the counter's, which it hasn't got.
        assert!(compare_will_fire(1, 0xff_fffe, bits, shortest, longest));
        assert!(compare_will_fire(0x0100_0005, 3, bits, shortest, longest));
        assert_eq!(compare_ahead(1, 0xff_ffff, bits), 2);
        assert_eq!(compare_ahead(1, u32::MAX, 32), 2);
    }

    /// SysTick as the manual has it: each access takes a count, a write of the current value leaves it
    /// at zero for a count and then loads it, and the flag is set as it reloads. Or, with `lag`, as
    /// QEMU's is: past zero it reads zero until its timer's callback runs, which reloads it, counting
    /// from when it should have, and sets the flag.
    struct Model {
        time: u64,
        value: u32,
        load: u32,
        flag: bool,
        reloads: Vec<u64>,
        lag: u64,
        /// Counts it has been at zero for.
        overdue: u64,
        /// Counts taken by each access.
        access: u64,
        restarts: u64,
        /// Counts the next write of the next period's length is held up by, before it takes, as a
        /// host can hold up QEMU.
        stall: u64,
        /// Or held up at any access at all, one in this many, for up to `hold_up` counts.
        hold_ups: Option<(Rng, u64, u64)>,
        /// How long all of those were.
        held: u64,
    }

    impl Model {
        fn new(period: u32) -> Self {
            Self {
                time: 0,
                value: period - 1,
                load: period - 1,
                flag: false,
                reloads: Vec::new(),
                lag: 0,
                overdue: 0,
                access: 1,
                restarts: 0,
                stall: 0,
                hold_ups: None,
                held: 0,
            }
        }

        fn advance(&mut self, mut counts: u64) {
            while counts > 0 {
                if self.value > 0 {
                    let step = counts.min(u64::from(self.value));
                    self.value -= step as u32;
                    self.time += step;
                    counts -= step;
                    continue;
                }
                counts -= 1;
                self.time += 1;
                self.overdue += 1;
                if self.overdue > self.lag {
                    self.value = self.load.saturating_sub(self.lag as u32);
                    self.flag = true;
                    self.reloads.push(self.time);
                    self.overdue = 0;
                }
            }
        }
    }

    impl Model {
        fn held_up(&mut self) {
            if let Some((rng, one_in, most)) = &mut self.hold_ups
                && rng.below(*one_in) == 0
            {
                let counts = rng.below(*most);
                self.held += counts;
                self.advance(counts);
            }
        }
    }

    impl DownCounter for Model {
        fn value(&mut self) -> u32 {
            self.held_up();
            let value = self.value;
            self.advance(self.access);
            value
        }

        fn take_wrapped(&mut self) -> bool {
            self.held_up();
            let flag = core::mem::take(&mut self.flag);
            self.advance(self.access);
            flag
        }

        fn set_next(&mut self, period: u32) {
            let stall = core::mem::take(&mut self.stall);
            self.held += stall;
            self.advance(stall);
            self.held_up();
            self.load = period - 1;
            self.advance(self.access);
        }

        fn restart(&mut self, period: u32) {
            self.load = period - 1;
            self.flag = false;
            self.overdue = 0;
            self.restarts += 1;
            // Zero for a count, then loaded without counting as a wrap, and looked at until it is.
            self.time += 1;
            self.value = self.load;
            self.advance(self.access);
        }
    }

    const SHORTEST: u32 = 64;
    const LONGEST: u32 = 1 << 24;

    /// How far behind the model's time the clock may be: each restart loses what the reading before
    /// it, the restart itself and the arithmetic between took, and each reading lags by its accesses.
    fn slack(model: &Model) -> u64 {
        10 + model.restarts * 10
    }

    /// Runs to the next reload and reads the clock there, as its interrupt does. Says when it was.
    fn interrupt(model: &mut Model, clock: &mut Reloading, step: u64) -> u64 {
        // One that came while the clock wasn't looking is pending, and taken at once.
        if model.flag {
            model.advance(step);
            clock.now(model);
            return *model.reloads.last().unwrap();
        }
        let reloads = model.reloads.len();
        model.advance(u64::from(model.value).saturating_sub(step));
        while model.reloads.len() == reloads {
            model.advance(step);
        }
        clock.now(model);
        model.reloads[reloads]
    }

    #[test]
    fn counts_across_reloads_left_alone() {
        let mut model = Model::new(1000);
        let mut clock = Reloading::new(1000);
        let mut last = 0;
        for step in 0..5000 {
            model.advance(1 + step % 450);
            let now = clock.now(&mut model);
            assert!(now >= last);
            assert!(
                now <= model.time && model.time - now <= slack(&model),
                "{now} {}",
                model.time
            );
            last = now;
        }
    }

    #[test]
    fn a_reload_between_looking_at_the_flag_and_the_counter_is_seen_once() {
        // Read early in a period, then just before it ends, so that it reloads between the looks.
        for offset in 0..8 {
            let mut model = Model::new(1000);
            let mut clock = Reloading::new(1000);
            model.advance(5);
            clock.now(&mut model);
            model.advance(990 - 5 - 3 + offset);
            let now = clock.now(&mut model);
            assert!(
                model.time - now <= slack(&model),
                "offset {offset}: {now} {}",
                model.time
            );
            model.advance(10);
            let now = clock.now(&mut model);
            assert!(
                now <= model.time && model.time - now <= slack(&model),
                "offset {offset}: {now} {}",
                model.time
            );
        }
    }

    #[test]
    fn a_reload_qemu_is_late_with_neither_goes_back_nor_loses_time() {
        let mut model = Model::new(500);
        model.lag = 5;
        let mut clock = Reloading::new(500);
        let mut last = 0;
        for step in 0..20_000 {
            model.advance(1 + step % 7);
            let now = clock.now(&mut model);
            assert!(now >= last, "went back from {last} to {now}");
            last = now;
        }
        assert!(model.time - last <= slack(&model) + model.lag);
    }

    #[test]
    fn a_steady_tick_settles_into_reloading_by_itself() {
        for tick in [25_000, 1000, 3_000_000] {
            let mut model = Model::new(LONGEST);
            let mut clock = Reloading::new(LONGEST);
            model.advance(12_345);
            let mut at = 50_000;
            clock.set_alarm(&mut model, at, SHORTEST, LONGEST);
            for _ in 0..200 {
                let fired = interrupt(&mut model, &mut clock, 13);
                if fired >= at {
                    assert!(fired - at <= slack(&model), "tick {tick}: at {at}, fired {fired}");
                    at += tick;
                }
                clock.set_alarm(&mut model, at, SHORTEST, LONGEST);
            }
            assert!(model.restarts <= 2, "tick {tick}: {} restarts", model.restarts);
            let now = clock.now(&mut model);
            assert!(model.time - now <= slack(&model));
        }
    }

    #[test]
    fn idle_reloads_only_as_often_as_its_width() {
        let mut model = Model::new(LONGEST);
        let mut clock = Reloading::new(LONGEST);
        for _ in 0..10 {
            clock.set_alarm(&mut model, u64::MAX, SHORTEST, LONGEST);
            interrupt(&mut model, &mut clock, 29);
        }
        assert_eq!(model.restarts, 0);
        assert_eq!(model.reloads.len(), 10);
        assert!(
            model
                .reloads
                .windows(2)
                .all(|pair| pair[1] - pair[0] == u64::from(LONGEST))
        );
    }

    #[test]
    fn alarms_come_when_asked_and_time_keeps() {
        for seed in 0..20 {
            let mut rng = Rng::new(seed);
            let mut model = Model::new(LONGEST);
            let mut clock = Reloading::new(LONGEST);
            let mut last = 0;
            for _ in 0..200 {
                let now = clock.now(&mut model);
                assert!(now >= last);
                last = now;
                let at = match rng.below(4) {
                    0 => now.saturating_sub(rng.below(100)),
                    1 => now + rng.below(2000),
                    2 => now + rng.below(1 << 26),
                    _ => u64::MAX,
                };
                // As the kernel does: asks again after each interrupt until it's there. Each comes
                // when asked, or within the counter's reach of being asked, whichever is sooner.
                loop {
                    let asked = clock.now(&mut model);
                    clock.set_alarm(&mut model, at, SHORTEST, LONGEST);
                    let fired = interrupt(&mut model, &mut clock, 1 + rng.below(30));
                    let due = at.min(asked + u64::from(LONGEST)).max(asked + u64::from(SHORTEST));
                    assert!(
                        fired <= due + slack(&model) + 2 * u64::from(SHORTEST),
                        "seed {seed}: fired {fired}, due {due}"
                    );
                    if at == u64::MAX || fired + slack(&model) >= at {
                        break;
                    }
                }
                let now = clock.now(&mut model);
                assert!(
                    now <= model.time && model.time - now <= slack(&model),
                    "seed {seed}: {now} {}",
                    model.time
                );
            }
        }
    }

    #[test]
    fn a_reload_while_the_next_length_is_written_takes_the_length_that_fits() {
        // As QEMU did, held up by the host: idle, so the next period is the longest, and an alarm
        // just past the coming reload sets a short one, but the reload comes before the write.
        for stall in [0, 100, 600, 2000, 20_000] {
            for lead in [40, 200, 1000] {
                let mut model = Model::new(LONGEST);
                let mut clock = Reloading::new(LONGEST);
                interrupt(&mut model, &mut clock, 9);
                clock.set_alarm(&mut model, u64::MAX, SHORTEST, LONGEST);
                let end = clock.next_reload();
                model.advance(end - lead - model.time);
                let at = end + 5000;
                model.stall = stall;
                clock.set_alarm(&mut model, at, SHORTEST, LONGEST);
                model.stall = 0;
                let now = clock.now(&mut model);
                assert!(
                    model.time - now <= slack(&model),
                    "stall {stall}, lead {lead}: {now} {}",
                    model.time
                );
                // The kernel asks again after each interrupt until it's there.
                loop {
                    let fired = interrupt(&mut model, &mut clock, 7);
                    assert!(
                        fired <= at.max(model.time - 7) + slack(&model) + u64::from(SHORTEST),
                        "stall {stall}, lead {lead}: fired {fired}, at {at}"
                    );
                    if fired + slack(&model) >= at {
                        break;
                    }
                    clock.set_alarm(&mut model, at, SHORTEST, LONGEST);
                }
                let now = clock.now(&mut model);
                assert!(
                    model.time - now <= slack(&model),
                    "stall {stall}, lead {lead}: {now} {}",
                    model.time
                );
            }
        }
    }

    /// As the kernel uses it at 100,000 ticks a second on 25 MHz, with a periodic timer, a slice and
    /// sleeps, on a host that holds QEMU up now and then for up to a millisecond: it may fall behind,
    /// by reloads that go by unseen while it's held up, but never by more than it was held up, and it
    /// never runs ahead.
    #[test]
    fn held_up_anywhere_it_never_runs_ahead_or_further_behind_than_that() {
        for seed in 0..60 {
            let mut rng = Rng::new(500 + seed);
            let mut model = Model::new(LONGEST);
            model.hold_ups = Some((Rng::new(900 + seed), 50, 25_000));
            let mut clock = Reloading::new(LONGEST);
            let mut last = 0;
            for step in 0..3000 {
                let now = clock.now(&mut model);
                assert!(now >= last, "seed {seed}, step {step}: back from {last} to {now}");
                assert!(
                    now <= model.time,
                    "seed {seed}, step {step}: ahead, {now} at {}",
                    model.time
                );
                let behind = model.time - now;
                assert!(
                    behind <= model.held + slack(&model),
                    "seed {seed}, step {step}: {behind} behind, held {}",
                    model.held
                );
                last = now;
                let at = match rng.below(4) {
                    0 => (now / 6250 + 1) * 6250,
                    1 => now + 2500,
                    2 => now + rng.below(100_000),
                    _ => u64::MAX,
                };
                clock.set_alarm(&mut model, at, SHORTEST, LONGEST);
                interrupt(&mut model, &mut clock, 1 + rng.below(30));
            }
        }
    }

    /// As `tests/timing:micros` has it, on QEMU, whose reload is late by its 10 microseconds: an
    /// alarm a few hundred microseconds off set again and again, and the clock read between, with
    /// interrupts only now and then, all on a host that holds QEMU up.
    #[test]
    fn alarms_set_again_and_again_while_held_up_never_take_it_back() {
        for seed in 0..200 {
            let mut rng = Rng::new(7000 + seed);
            let mut model = Model::new(LONGEST);
            model.lag = 250;
            model.hold_ups = Some((Rng::new(8000 + seed), 40, 50_000));
            let mut clock = Reloading::new(LONGEST);
            let mut last = 0;
            for step in 0..2000 {
                let now = clock.now(&mut model);
                let at = now + 5000 + rng.below(17_500);
                clock.set_alarm(&mut model, at, SHORTEST, LONGEST);
                for _ in 0..3 {
                    model.advance(rng.below(200));
                    let now = clock.now(&mut model);
                    assert!(now >= last, "seed {seed}, step {step}: back from {last} to {now}");
                    assert!(
                        now <= model.time,
                        "seed {seed}, step {step}: ahead, {now} at {}",
                        model.time
                    );
                    last = now;
                }
                if rng.below(4) == 0 {
                    interrupt(&mut model, &mut clock, 1 + rng.below(30));
                }
            }
        }
    }

    #[test]
    fn an_alarm_already_passed_comes_at_once() {
        let mut model = Model::new(LONGEST);
        let mut clock = Reloading::new(LONGEST);
        model.advance(10_000);
        clock.set_alarm(&mut model, 5, SHORTEST, LONGEST);
        let reloads = model.reloads.len();
        model.advance(u64::from(SHORTEST) + 1);
        assert_eq!(model.reloads.len(), reloads + 1);
    }

    #[test]
    fn a_later_alarm_waits_for_the_reload_and_then_its_own() {
        let mut model = Model::new(1000);
        let mut clock = Reloading::new(1000);
        model.advance(100);
        clock.set_alarm(&mut model, 5000, SHORTEST, LONGEST);
        assert_eq!(model.restarts, 0);
        assert_eq!(interrupt(&mut model, &mut clock, 7), 1000);
        clock.set_alarm(&mut model, 5000, SHORTEST, LONGEST);
        assert_eq!(interrupt(&mut model, &mut clock, 7), 5000);
        assert_eq!(model.restarts, 0);
    }
}
