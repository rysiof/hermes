//! A PTP clock, after Zephyr's `ptp_clock` class: `ptp_clock_get`, `_set`, `_adjust` and `_rate_adjust`. There's
//! no clock in hardware here with registers for PTP, so this is the one clock a software PTP stack has: the
//! system timer's counter in nanoseconds, through an offset and a rate, as `kcore::ptp::clock::SoftClock`
//! keeps them. Kernel time, in ticks, is never touched by it, so timeouts and sleeps don't jump when it's
//! stepped.

use crate::sync::Locked;
use crate::time::{self, Timeout};
use hermes_kcore::ptp::clock::SoftClock;
pub use hermes_kcore::ptp::message::Timestamp;

static CLOCK: Locked<SoftClock> = Locked::new(SoftClock::new());

/// The local time it's steered from: nanoseconds by the system timer's counter.
pub fn local_nanos() -> i64 {
    time::cycles_to_nanos(time::cycles()) as i64
}

/// Runs something with the clock held, and the local time as of taking it.
pub fn with<T>(action: impl FnOnce(&mut SoftClock, i64) -> T) -> T {
    let mut clock = match CLOCK.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(error) => panic!("the PTP clock's lock: {error:?}"),
    };
    let local = local_nanos();
    action(&mut clock, local)
}

/// The time, in nanoseconds since PTP's epoch.
pub fn now() -> i64 {
    with(|clock, local| clock.at(local))
}

/// The time, as PTP's messages say it.
pub fn get() -> Timestamp {
    Timestamp::from_nanos(now())
}

/// Sets the time.
pub fn set(time: Timestamp) {
    with(|clock, local| clock.set(local, time.to_nanos()));
}

/// Steps the time by so many nanoseconds.
pub fn adjust(offset: i64) {
    with(|clock, local| clock.step(local, offset));
}

/// Its rate against the counter, in parts per billion: positive is faster.
pub fn rate_ppb() -> f64 {
    with(|clock, _| clock.rate_ppb())
}

/// Sets its rate, from now on, so that the time doesn't jump. Zephyr's `ptp_clock_rate_adjust` takes a
/// ratio; this takes what that is less one, in parts per billion.
pub fn rate_adjust(ppb: f64) {
    with(|clock, local| clock.set_rate_ppb(local, ppb));
}
