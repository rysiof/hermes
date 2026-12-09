//! What a counter's driver has to decide: a counter that looks the same, counting up to its top value
//! and wrapping, over hardware that counts down, is short, or has only one interrupt.

/// Why a counter didn't do what was asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CounterError {
    /// This hardware can't do that, such as changing the top of a counter fixed at its width.
    NotSupported,
    /// The top value or alarm is out of range.
    Invalid,
    /// An alarm is already set, or the counter's top can't change while one is.
    Busy,
}

/// The count of a hardware counter going down from `top`, as a counter going up to it.
pub const fn up_from_down(value: u64, top: u64) -> u64 {
    top - if value < top { value } else { top }
}

/// Where a free-running position lands on a counter wrapping after `top`.
pub const fn wrapped(position: u64, top: u64) -> u64 {
    match top.checked_add(1) {
        Some(period) => position % period,
        None => position,
    }
}

/// Checks a request for an alarm `ticks` from now on a counter that wraps after `top`. A longer
/// alarm than one trip round would be ambiguous on hardware that compares against the count.
pub const fn check_alarm(ticks: u64, top: u64) -> Result<(), CounterError> {
    if ticks == 0 || ticks > top {
        Err(CounterError::Invalid)
    } else {
        Ok(())
    }
}

/// Decides what a comparator counting freely, like an HPET's, should be set to. It only fires when
/// the count passes it, so a target that may have gone by already has to be chosen again further on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Comparator {
    /// As little time as it takes to write the comparator and be sure it took.
    pub min_ticks: u64,
}

impl Comparator {
    /// The value to write, `ticks` after `now`.
    pub const fn target(&self, now: u64, ticks: u64) -> u64 {
        now.wrapping_add(if ticks > self.min_ticks { ticks } else { self.min_ticks })
    }

    /// Having written `target`, true if the count hadn't reached it by `later`, so it will fire.
    pub const fn armed_in_time(&self, target: u64, later: u64) -> bool {
        target.wrapping_sub(later) as i64 > 0
    }
}

/// What to do after the hardware's period has ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Expiry {
    /// The count went past the top.
    pub wrapped: bool,
    /// The alarm's time has come.
    pub alarm: bool,
    /// How many ticks the hardware should count down next.
    pub next_load: u64,
}

/// A counter over a one-shot or reloading down counter with one interrupt, and maybe with few bits.
/// The hardware only ever counts to the next thing that matters: the top, the alarm, or how far it
/// can go, whichever comes first. This keeps the position and works out each period.
///
/// Elapsed time in a period is the driver's reading of its hardware. Everything happens in its
/// interrupt or with interrupts masked.
#[derive(Clone, Copy, Debug)]
pub struct Segments {
    top: u64,
    max_load: u64,
    min_load: u64,
    /// Where the count was when this period began.
    start: u64,
    load: u64,
    /// How many ticks to the alarm from when this period began.
    alarm: Option<u64>,
}

impl Segments {
    /// `max_load` and `min_load` bound what the hardware can be loaded with.
    pub const fn new(top: u64, min_load: u64, max_load: u64) -> Self {
        let mut this = Self {
            top,
            max_load,
            min_load,
            start: 0,
            load: 0,
            alarm: None,
        };
        this.load = this.next_load();
        this
    }

    /// Ticks in the period the hardware is on now.
    pub const fn load(&self) -> u64 {
        self.load
    }

    pub const fn top(&self) -> u64 {
        self.top
    }

    pub const fn alarm_is_set(&self) -> bool {
        self.alarm.is_some()
    }

    /// The count, given how long this period has been going.
    pub const fn read(&self, elapsed: u64) -> u64 {
        wrapped(self.start.wrapping_add(elapsed), self.top)
    }

    const fn next_load(&self) -> u64 {
        let to_top = self.top - self.start + 1;
        let mut load = if to_top < self.max_load { to_top } else { self.max_load };
        if let Some(alarm) = self.alarm
            && alarm < load
        {
            load = alarm;
        }
        if load < self.min_load { self.min_load } else { load }
    }

    /// Moves on to a new period, `elapsed` into the old one, and returns its length.
    fn restart(&mut self, elapsed: u64) -> u64 {
        self.start = self.read(elapsed);
        if let Some(alarm) = &mut self.alarm {
            *alarm = alarm.saturating_sub(elapsed).max(1);
        }
        self.load = self.next_load();
        self.load
    }

    /// Sets an alarm. Returns the new period to give the hardware, as its current one may end after that.
    pub fn set_alarm(&mut self, elapsed: u64, ticks: u64) -> Result<u64, CounterError> {
        check_alarm(ticks, self.top)?;
        if self.alarm.is_some() {
            return Err(CounterError::Busy);
        }
        let _ = self.restart(elapsed);
        self.alarm = Some(ticks);
        self.load = self.next_load();
        Ok(self.load)
    }

    /// Forgets the alarm. Returns the new period, which is longer if the alarm was what ended it.
    pub fn cancel_alarm(&mut self, elapsed: u64) -> u64 {
        let _ = self.restart(elapsed);
        self.alarm = None;
        self.load = self.next_load();
        self.load
    }

    /// Changes the top and starts again from zero.
    pub fn set_top(&mut self, top: u64) -> Result<u64, CounterError> {
        if top == 0 {
            return Err(CounterError::Invalid);
        }
        if self.alarm.is_some() {
            return Err(CounterError::Busy);
        }
        self.top = top;
        self.start = 0;
        self.load = self.next_load();
        Ok(self.load)
    }

    /// Notes that the count stopped `elapsed` into this period, and returns how long a period to
    /// give the hardware when it starts again, as what's left of this one.
    pub fn stop(&mut self, elapsed: u64) -> u64 {
        self.restart(elapsed)
    }

    /// The hardware's period ended, and it's now `over` ticks into whatever came next.
    pub fn on_expiry(&mut self, over: u64) -> Expiry {
        let consumed = self.load + over;
        let to_top = self.top - self.start + 1;
        let wrapped = consumed >= to_top;
        let alarm = matches!(self.alarm, Some(at) if at <= consumed);
        self.start = self.read(consumed);
        self.alarm = match self.alarm {
            Some(at) if at > consumed => Some(at - consumed),
            _ => None,
        };
        self.load = self.next_load();
        Expiry {
            wrapped,
            alarm,
            next_load: self.load,
        }
    }
}

pub mod nrf_timer;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    #[test]
    fn counting_down_reads_as_counting_up() {
        assert_eq!(up_from_down(100, 100), 0);
        assert_eq!(up_from_down(0, 100), 100);
        assert_eq!(up_from_down(99, 100), 1);
        // A reading above the top, just after the top changed.
        assert_eq!(up_from_down(200, 100), 0);
    }

    #[test]
    fn positions_wrap_after_the_top_not_at_it() {
        assert_eq!(wrapped(0, 9), 0);
        assert_eq!(wrapped(9, 9), 9);
        assert_eq!(wrapped(10, 9), 0);
        assert_eq!(wrapped(25, 9), 5);
        assert_eq!(wrapped(u64::MAX, u64::MAX), u64::MAX);
    }

    #[test]
    fn alarms_must_be_within_one_trip_round() {
        assert_eq!(check_alarm(1, 10), Ok(()));
        assert_eq!(check_alarm(10, 10), Ok(()));
        assert_eq!(check_alarm(11, 10), Err(CounterError::Invalid));
        assert_eq!(check_alarm(0, 10), Err(CounterError::Invalid));
    }

    #[test]
    fn a_comparator_is_never_set_too_close() {
        let c = Comparator { min_ticks: 100 };
        assert_eq!(c.target(1000, 5), 1100);
        assert_eq!(c.target(1000, 500), 1500);
        assert!(c.armed_in_time(1100, 1099));
        assert!(!c.armed_in_time(1100, 1100));
        assert!(!c.armed_in_time(1100, 1101));
        // Round the end of a 64-bit counter, which is the only place an ordinary comparison fails.
        assert!(c.armed_in_time(c.target(u64::MAX - 10, 50), u64::MAX));
        assert!(!c.armed_in_time(5, 6));
    }

    /// The hardware: counts down what it's loaded with, to the tick. Also a model of what a counter
    /// is supposed to do, as simple as can be: a position, a wrap, and a countdown to the alarm.
    struct Model {
        segments: Segments,
        elapsed: u64,
        position: u64,
        top: u64,
        alarm: Option<u64>,
        fired: u32,
        wraps: u32,
    }

    impl Model {
        fn new(top: u64, min_load: u64, max_load: u64) -> Self {
            Self {
                segments: Segments::new(top, min_load, max_load),
                elapsed: 0,
                position: 0,
                top,
                alarm: None,
                fired: 0,
                wraps: 0,
            }
        }

        /// One tick, with the interrupt handled `latency` ticks after it happens.
        fn tick(&mut self, latency: u64, min_load: u64) {
            self.elapsed += 1;
            self.position += 1;
            if self.position > self.top {
                self.position = 0;
                self.wraps += 1;
            }
            if let Some(alarm) = &mut self.alarm {
                *alarm -= 1;
                if *alarm == 0 {
                    self.alarm = None;
                    self.fired += 1;
                }
            }
            if self.elapsed == self.segments.load() {
                // The model goes on while the handler is on its way.
                for _ in 0..latency {
                    self.position += 1;
                    if self.position > self.top {
                        self.position = 0;
                        self.wraps += 1;
                    }
                    if let Some(alarm) = &mut self.alarm {
                        *alarm -= 1;
                        if *alarm == 0 {
                            self.alarm = None;
                            self.fired += 1;
                        }
                    }
                }
                let expiry = self.segments.on_expiry(latency);
                self.elapsed = 0;
                assert!(expiry.next_load >= min_load);
                self.check();
            }
        }

        fn check(&self) {
            assert_eq!(self.segments.read(self.elapsed), self.position, "{:?}", self.segments);
        }
    }

    #[test]
    fn a_counter_with_an_ideal_interrupt_matches_the_model() {
        let mut rng = Rng::new(0x1234);
        for round in 0..300 {
            let top = 1 + rng.next() % if round % 3 == 0 { 50 } else { 5000 };
            let max_load = 1 + rng.next() % 3000;
            let mut model = Model::new(top, 1, max_load);
            for _ in 0..2000 {
                match rng.next() % 40 {
                    0 if model.alarm.is_none() => {
                        let ticks = 1 + rng.next() % top;
                        model.segments.set_alarm(model.elapsed, ticks).unwrap();
                        model.elapsed = 0;
                        model.alarm = Some(ticks);
                    }
                    1 if model.alarm.is_some() => {
                        model.segments.cancel_alarm(model.elapsed);
                        model.elapsed = 0;
                        model.alarm = None;
                    }
                    2 if model.alarm.is_some() => {
                        assert_eq!(model.segments.set_alarm(model.elapsed, 1), Err(CounterError::Busy));
                        assert_eq!(model.segments.set_top(top), Err(CounterError::Busy));
                    }
                    3 => {
                        // Stopping and starting costs no ticks, and changes nothing.
                        model.segments.stop(model.elapsed);
                        model.elapsed = 0;
                    }
                    _ => model.tick(0, 1),
                }
                model.check();
                assert_eq!(model.segments.alarm_is_set(), model.alarm.is_some());
            }
        }
    }

    /// Every alarm fires when its time comes, in the period that ends at that time, and every wrap
    /// is reported, with a handler that takes no time. This watches what the driver is told.
    #[test]
    fn expiries_say_exactly_when_alarms_and_wraps_happen() {
        let mut rng = Rng::new(0x777);
        for _ in 0..300 {
            let top = 1 + rng.next() % 200;
            let max_load = 1 + rng.next() % 300;
            let mut segments = Segments::new(top, 1, max_load);
            let mut elapsed = 0;
            let mut position = 0;
            let mut alarm: Option<u64> = None;
            for _ in 0..3000 {
                if alarm.is_none() && rng.next().is_multiple_of(20) {
                    let ticks = 1 + rng.next() % top;
                    segments.set_alarm(elapsed, ticks).unwrap();
                    elapsed = 0;
                    alarm = Some(ticks);
                }
                elapsed += 1;
                position += 1;
                let model_wrap = position > top;
                if model_wrap {
                    position = 0;
                }
                let mut model_alarm = false;
                if let Some(at) = &mut alarm {
                    *at -= 1;
                    if *at == 0 {
                        alarm = None;
                        model_alarm = true;
                    }
                }
                if elapsed == segments.load() {
                    let expiry = segments.on_expiry(0);
                    elapsed = 0;
                    assert_eq!(expiry.wrapped, model_wrap);
                    assert_eq!(expiry.alarm, model_alarm);
                } else {
                    assert!(!model_wrap, "the count went past the top in mid period");
                    assert!(!model_alarm, "an alarm's time went by in mid period");
                }
            }
        }
    }

    /// A slow handler can't lose count, and an alarm that's passed during the delay still fires.
    #[test]
    fn late_handlers_lose_nothing() {
        let mut rng = Rng::new(0x99);
        for _ in 0..300 {
            let top = 10 + rng.next() % 2000;
            let max_load = 1 + rng.next() % 3000;
            let mut model = Model::new(top, 1, max_load);
            for _ in 0..3000 {
                if model.alarm.is_none() && rng.next().is_multiple_of(50) {
                    let ticks = 1 + rng.next() % top;
                    model.segments.set_alarm(model.elapsed, ticks).unwrap();
                    model.elapsed = 0;
                    model.alarm = Some(ticks);
                }
                let latency = rng.next() % 40;
                model.tick(latency, 1);
                model.check();
            }
        }
    }

    #[test]
    fn a_short_counter_can_have_a_long_top() {
        let mut segments = Segments::new(1_000_000, 1, 1000);
        assert_eq!(segments.load(), 1000);
        let mut expiries = 0;
        loop {
            let expiry = segments.on_expiry(0);
            expiries += 1;
            if expiry.wrapped {
                break;
            }
        }
        assert_eq!(expiries, 1001);
    }

    #[test]
    fn the_shortest_period_is_what_the_hardware_can_do() {
        let mut segments = Segments::new(1000, 25, 1000);
        assert_eq!(segments.set_alarm(0, 3).unwrap(), 25);
        // It went off late, as it had to, and it did go off.
        let expiry = segments.on_expiry(0);
        assert!(expiry.alarm);
        assert_eq!(segments.read(0), 25);
    }

    #[test]
    fn stopping_keeps_the_count_and_the_alarm() {
        let mut segments = Segments::new(1000, 1, 1000);
        segments.set_alarm(0, 300).unwrap();
        assert_eq!(segments.stop(100), 200);
        assert_eq!(segments.read(0), 100);
        assert!(segments.alarm_is_set());
        assert!(segments.on_expiry(0).alarm);
        assert_eq!(segments.read(0), 300);
    }

    #[test]
    fn a_new_top_starts_from_zero() {
        let mut segments = Segments::new(1000, 1, 5000);
        segments.on_expiry(0);
        assert_eq!(segments.set_top(0), Err(CounterError::Invalid));
        assert_eq!(segments.set_top(99).unwrap(), 100);
        assert_eq!(segments.read(0), 0);
        assert_eq!(segments.read(100), 0);
        assert_eq!(segments.read(99), 99);
    }

    #[test]
    fn a_cancelled_alarm_doesnt_shorten_anything_afterwards() {
        let mut segments = Segments::new(1000, 1, 5000);
        assert_eq!(segments.set_alarm(0, 100).unwrap(), 100);
        assert_eq!(segments.cancel_alarm(50), 951);
        assert_eq!(segments.read(0), 50);
        let expiry = segments.on_expiry(0);
        assert!(!expiry.alarm);
        assert!(expiry.wrapped);
    }
}
