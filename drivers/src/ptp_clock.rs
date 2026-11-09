//! PTP hardware clocks, after Zephyr's `ptp_clock` class: `get`, `set`, `adjust`, `adjust_rate` in scaled
//! parts per million and the older `rate_adjust` by a ratio. A clock is found through the Ethernet device it's
//! part of, by [`crate::ethernet::Ethernet::ptp_clock`], as Zephyr's `net_eth_get_ptp_clock` finds it.
//!
//! As well as the time, a clock here has a counter under it, [`PtpClock::local`]: what its timestamps are
//! in, which its rate moves but `set` and `adjust` never do, so that a timestamp taken before a step is still
//! good after it. The time is that counter through an offset, [`PtpClock::time_at`].

pub use hermes_kcore::ethernet::intel::{SCALED_PPM_ONE, ratio_to_scaled_ppm, scaled_ppm_to_ppb};

/// Why a clock couldn't do what it was asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PtpClockError {
    /// A rate past what it can be set to.
    OutOfRange,
    /// Another thread has it. Try again.
    Busy,
}

pub trait PtpClock: Sync {
    /// The time, in nanoseconds from PTP's epoch.
    fn get(&self) -> i64 {
        self.time_at(self.local())
    }

    /// Sets the time.
    fn set(&self, time: i64);

    /// Steps the time by so many nanoseconds.
    fn adjust(&self, offset: i64);

    /// Sets its rate, in parts per million with 16 bits of fraction: Zephyr's `ptp_clock_adjust_rate`.
    fn adjust_rate(&self, scaled_ppm: i64) -> Result<(), PtpClockError>;

    /// Sets its rate as a ratio to nominal: Zephyr's older, now deprecated, `ptp_clock_rate_adjust`.
    fn rate_adjust(&self, ratio: f64) -> Result<(), PtpClockError> {
        self.adjust_rate(ratio_to_scaled_ppm(ratio))
    }

    /// The rate it's set to, in scaled parts per million.
    fn rate(&self) -> i64;

    /// The counter under the time, in nanoseconds.
    fn local(&self) -> i64;

    /// The time at a reading of the counter.
    fn time_at(&self, local: i64) -> i64;

    /// Makes the time `time` at the counter's `local`.
    fn set_at(&self, local: i64, time: i64);
}
