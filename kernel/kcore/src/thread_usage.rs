//! How much CPU a thread has used, in whatever a clock counts, after Zephyr's `SCHED_THREAD_USAGE`. The
//! kernel says when a thread goes on and comes off the CPU, and each [`Usage`] keeps the sums.
//!
//! A clock that wraps is fine, so long as no stint on the CPU is longer than the clock's whole range,
//! as only the difference between two readings is ever used.

/// What's been counted for one thread.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Usage {
    /// Everything it's used, to the last time it came off the CPU.
    pub total: u64,
    /// How many stints that took.
    pub stints: u32,
    /// The longest single stint.
    pub longest: u64,
    /// When it went on, if it's on.
    started: Option<u64>,
}

/// One thread's numbers as they stand at some moment.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct UsageReport {
    /// Everything it's used, including the stint it's on now.
    pub total: u64,
    /// The stint it's on now, or 0.
    pub current: u64,
    /// The longest whole stint or the one in progress.
    pub longest: u64,
    /// The mean of all its stints, including the one in progress, or 0 if it hasn't had one.
    pub average: u64,
    pub stints: u32,
}

impl Usage {
    pub const fn new() -> Self {
        Self {
            total: 0,
            stints: 0,
            longest: 0,
            started: None,
        }
    }

    /// It's going on the CPU, with the clock saying `now`.
    pub fn start(&mut self, now: u64) {
        self.started = Some(now);
    }

    /// It's coming off the CPU. Coming off without having gone on, as the boot flow does, counts nothing.
    pub fn stop(&mut self, now: u64, mask: u64) {
        if let Some(started) = self.started.take() {
            let stint = now.wrapping_sub(started) & mask;
            self.total = self.total.saturating_add(stint);
            self.stints = self.stints.saturating_add(1);
            self.longest = self.longest.max(stint);
        }
    }

    pub fn report(&self, now: u64, mask: u64) -> UsageReport {
        let current = self.started.map_or(0, |started| now.wrapping_sub(started) & mask);
        let total = self.total.saturating_add(current);
        let stints = self.stints.saturating_add(u32::from(self.started.is_some()));
        UsageReport {
            total,
            current,
            longest: self.longest.max(current),
            average: if stints == 0 { 0 } else { total / u64::from(stints) },
            stints,
        }
    }

    /// Whether it's on the CPU now.
    pub const fn is_running(&self) -> bool {
        self.started.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    const ALL: u64 = u64::MAX;

    #[test]
    fn a_thread_never_run_has_used_nothing() {
        assert_eq!(Usage::new().report(1000, ALL), UsageReport::default());
    }

    #[test]
    fn a_stint_in_progress_is_counted_but_not_kept() {
        let mut usage = Usage::new();
        usage.start(100);
        let now = usage.report(130, ALL);
        assert_eq!(
            (now.total, now.current, now.longest, now.average, now.stints),
            (30, 30, 30, 30, 1)
        );
        usage.stop(150, ALL);
        let now = usage.report(1000, ALL);
        assert_eq!((now.total, now.current, now.longest, now.stints), (50, 0, 50, 1));
    }

    #[test]
    fn longest_and_average_cover_every_stint() {
        let mut usage = Usage::new();
        for (on, off) in [(0, 10), (100, 130), (200, 220)] {
            usage.start(on);
            usage.stop(off, ALL);
        }
        let report = usage.report(500, ALL);
        assert_eq!(
            (report.total, report.longest, report.average, report.stints),
            (60, 30, 20, 3)
        );
    }

    #[test]
    fn stopping_without_starting_counts_nothing() {
        let mut usage = Usage::new();
        usage.stop(100, ALL);
        assert_eq!(usage.report(100, ALL), UsageReport::default());
    }

    #[test]
    fn a_clock_of_32_bits_wrapping_loses_nothing() {
        let mask = u64::from(u32::MAX);
        let mut usage = Usage::new();
        usage.start(0xffff_fff0);
        usage.stop(0x10, mask);
        assert_eq!(usage.total, 0x20);
    }

    #[test]
    fn the_sum_of_stints_is_the_time_on_the_cpu() {
        let mut rng = Rng::new(0x05a6e);
        let mut usage = Usage::new();
        let (mut now, mut expected, mut longest) = (0u64, 0u64, 0u64);
        for _ in 0..10_000 {
            now += rng.below(1000);
            usage.start(now);
            let stint = rng.below(5000);
            now += stint;
            usage.stop(now, ALL);
            expected += stint;
            longest = longest.max(stint);
        }
        let report = usage.report(now, ALL);
        assert_eq!(
            (report.total, report.longest, report.stints),
            (expected, longest, 10_000)
        );
    }
}
