//! A token bucket: how often someone who can't be trusted may do something.

/// Up to `burst` at once, then `rate` per second. Credit is kept in fractions of a token so that
/// frequent calls, each too soon to earn a whole one, can't be starved or get ahead.
#[derive(Clone, Copy, Debug)]
pub struct TokenBucket {
    /// In units of 1/`tick_hz` of a token.
    credit: u64,
    last: u64,
    started: bool,
}

impl TokenBucket {
    pub const fn new() -> Self {
        Self {
            credit: 0,
            last: 0,
            started: false,
        }
    }

    /// Spends a token at time `now`, in ticks, if there is one.
    pub fn allow(&mut self, now: u64, rate: u32, burst: u32, tick_hz: u64) -> bool {
        let cost = tick_hz.max(1);
        let limit = (burst as u64).saturating_mul(cost);
        if self.started {
            let elapsed = now.saturating_sub(self.last);
            self.credit = self
                .credit
                .saturating_add(elapsed.saturating_mul(rate as u64))
                .min(limit);
        } else {
            self.started = true;
            self.credit = limit;
        }
        // Time doesn't go backwards, but a later tick mustn't be charged twice if it did.
        self.last = self.last.max(now);
        if self.credit >= cost {
            self.credit -= cost;
            true
        } else {
            false
        }
    }
}

impl Default for TokenBucket {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    const HZ: u64 = 1000;

    #[test]
    fn a_burst_then_nothing_until_time_passes() {
        let mut bucket = TokenBucket::new();
        for _ in 0..5 {
            assert!(bucket.allow(100, 10, 5, HZ));
        }
        assert!(!bucket.allow(100, 10, 5, HZ));
        assert!(!bucket.allow(199, 10, 5, HZ));
        assert!(bucket.allow(200, 10, 5, HZ));
        assert!(!bucket.allow(200, 10, 5, HZ));
    }

    #[test]
    fn credit_stops_at_the_burst() {
        let mut bucket = TokenBucket::new();
        assert!(bucket.allow(0, 10, 3, HZ));
        let allowed = (0..100).filter(|_| bucket.allow(1_000_000, 10, 3, HZ)).count();
        assert_eq!(allowed, 3);
    }

    #[test]
    fn a_rate_of_zero_only_ever_allows_the_burst() {
        let mut bucket = TokenBucket::new();
        let allowed = (0..100).filter(|t| bucket.allow(t * 1000, 0, 2, HZ)).count();
        assert_eq!(allowed, 2);
    }

    #[test]
    fn calls_too_frequent_to_earn_a_token_each_still_add_up() {
        let mut bucket = TokenBucket::new();
        // One call each tick for 10 s at 10 per second, with nothing left from the burst.
        let allowed = (0..10_000u64).filter(|t| bucket.allow(*t, 10, 1, HZ)).count();
        assert_eq!(allowed, 100);
    }

    #[test]
    fn huge_times_and_rates_saturate() {
        let mut bucket = TokenBucket::new();
        assert!(bucket.allow(0, u32::MAX, u32::MAX, u64::MAX));
        assert!(bucket.allow(u64::MAX, u32::MAX, u32::MAX, u64::MAX));
        assert!(TokenBucket::new().allow(u64::MAX, 0, 1, 0));
    }

    #[test]
    fn never_more_than_a_burst_and_the_rate_allow_under_random_calls() {
        for seed in 0..50 {
            let mut rng = Rng::new(seed);
            let rate = rng.below(200) as u32;
            let burst = 1 + rng.below(50) as u32;
            let mut bucket = TokenBucket::new();
            let (mut now, mut allowed) = (rng.below(1000), 0u64);
            let start = now;
            for _ in 0..5000 {
                now += rng.below(20);
                if bucket.allow(now, rate, burst, HZ) {
                    allowed += 1;
                }
                let earned = (now - start) * rate as u64 / HZ;
                assert!(allowed <= burst as u64 + earned, "seed {seed}: {allowed} by {now}");
            }
            // A caller too busy to let credit pile up past the burst gets all it's entitled to.
            let earned = (now - start) * rate as u64 / HZ;
            if rate <= 50 && burst >= 2 {
                assert!(allowed + 1 >= earned, "seed {seed}: only {allowed} of {earned}");
            }
        }
    }
}
