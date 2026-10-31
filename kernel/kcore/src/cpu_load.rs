//! How busy the CPU has been, from what's left over: time not spent in the idle thread.

/// What a load is worked out from, as counts that are allowed to wrap.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Reading {
    /// All time so far, in ticks.
    pub total: u32,
    /// Of that, what the idle thread has had.
    pub idle: u32,
}

/// Where a measurement began.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Meter {
    start: Reading,
}

impl Meter {
    pub const fn new() -> Self {
        Self {
            start: Reading { total: 0, idle: 0 },
        }
    }

    /// Thousandths of the time since the start not spent idle. With no time passed there's no telling,
    /// so that's `None`. The caller's rounding can make idle slightly more than total, which is zero.
    pub const fn load(&self, now: Reading) -> Option<u32> {
        let total = now.total.wrapping_sub(self.start.total);
        let idle = now.idle.wrapping_sub(self.start.idle);
        if total == 0 {
            return None;
        }
        if idle >= total {
            return Some(0);
        }
        Some(((total - idle) as u64 * 1000 / total as u64) as u32)
    }

    /// Starts a new measurement from here.
    pub const fn reset(&mut self, now: Reading) {
        self.start = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    fn reading(total: u32, idle: u32) -> Reading {
        Reading { total, idle }
    }

    #[test]
    fn busy_is_what_idle_isnt() {
        let meter = Meter::new();
        assert_eq!(meter.load(reading(1000, 1000)), Some(0));
        assert_eq!(meter.load(reading(1000, 0)), Some(1000));
        assert_eq!(meter.load(reading(1000, 250)), Some(750));
        assert_eq!(meter.load(reading(0, 0)), None);
        assert_eq!(meter.load(reading(10, 12)), Some(0));
    }

    #[test]
    fn it_measures_from_the_last_reset() {
        let mut meter = Meter::new();
        meter.reset(reading(1000, 900));
        assert_eq!(meter.load(reading(1000, 900)), None);
        assert_eq!(meter.load(reading(2000, 900)), Some(1000));
        assert_eq!(meter.load(reading(2000, 1650)), Some(250));
    }

    #[test]
    fn counts_can_wrap() {
        let mut meter = Meter::new();
        meter.reset(reading(u32::MAX - 10, u32::MAX - 100));
        assert_eq!(meter.load(reading(989, u32::MAX - 100)), Some(1000));
        assert_eq!(meter.load(reading(989, 399)), Some(500));
    }

    #[test]
    fn matches_floating_point_on_random_readings() {
        let mut rng = Rng::new(1);
        for _ in 0..5000 {
            let start = reading(rng.next() as u32, rng.next() as u32);
            let total = 1 + rng.below(1 << 28) as u32;
            let idle = rng.below(u64::from(total) + 1) as u32;
            let mut meter = Meter::new();
            meter.reset(start);
            let now = reading(start.total.wrapping_add(total), start.idle.wrapping_add(idle));
            let wanted = ((total - idle) as f64 * 1000.0 / total as f64) as u32;
            let got = meter.load(now).unwrap();
            assert!(got.abs_diff(wanted) <= 1, "{} and {}", got, wanted);
        }
    }
}
