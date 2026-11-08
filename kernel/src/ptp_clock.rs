//! A PTP clock, after Zephyr's `ptp_clock` class: `ptp_clock_get`, `_set`, `_adjust`, `_adjust_rate` in scaled
//! parts per million, and the older `_rate_adjust`. It's the one clock PTP steers.
//!
//! Without `CONFIG_NET_PKT_TIMESTAMP`, or with no Ethernet device that has a clock of its own, it's the system
//! timer's counter in nanoseconds, through an offset and a rate, as `kcore::ptp::clock::SoftClock` keeps them.
//! With it, it's the first ready Ethernet device's PTP hardware clock, as `hermes_drivers::ptp_clock` has them:
//! the 82576's SYSTIM, whose rate is set in hardware and whose time is its counter through an offset. Either
//! way kernel time, in ticks, is never touched by it, so timeouts and sleeps don't jump when it's stepped.

use crate::sync::Locked;
use crate::time::{self, Timeout};
use hermes_kcore::ptp::clock::{Clock, SoftClock};
pub use hermes_kcore::ptp::message::Timestamp;

static CLOCK: Locked<SoftClock> = Locked::new(SoftClock::new());

#[cfg(CONFIG_NET_PKT_TIMESTAMP)]
mod hardware {
    use hermes_drivers::ethernet;
    use hermes_drivers::ptp_clock::PtpClock;
    use hermes_kcore::ptp::clock::Clock;

    /// Whether the devices have been looked through, and what was found: they're all ready before `main`.
    static FOUND: crate::sync::Locked<Option<Option<&'static dyn PtpClock>>> = crate::sync::Locked::new(None);

    /// The clock of the first ready Ethernet device that has one.
    pub fn clock() -> Option<&'static dyn PtpClock> {
        let mut found = match FOUND.lock(crate::time::Timeout::Forever) {
            Ok(guard) => guard,
            Err(error) => panic!("the PTP clock's lock: {error:?}"),
        };
        *found.get_or_insert_with(|| {
            crate::device::all()
                .filter(|device| device.is_ready())
                .filter_map(ethernet::of)
                .find_map(|device| device.ptp_clock())
        })
    }

    /// A hardware clock as the clock PTP steers, whose local time is its counter.
    pub struct Hardware(pub &'static dyn PtpClock);

    /// The furthest a hardware clock's rate goes, in parts per billion: the servo's own limit is 500 ppm.
    const MAX_PPB: f64 = 1_000_000.0;

    impl Clock for Hardware {
        fn at(&self, local: i64) -> i64 {
            self.0.time_at(local)
        }

        fn set(&mut self, local: i64, time: i64) {
            self.0.set_at(local, time);
        }

        fn step(&mut self, _local: i64, offset: i64) {
            self.0.adjust(offset);
        }

        fn rate_ppb(&self) -> f64 {
            // Exact: scaled parts per million are a binary fraction of a part per million.
            self.0.rate() as f64 * 1000.0 / 65536.0
        }

        fn set_rate_ppb(&mut self, _local: i64, ppb: f64) {
            let ppb = ppb.clamp(-MAX_PPB, MAX_PPB);
            let _ = self.0.rate_adjust(1.0 + ppb / 1e9);
        }
    }
}

/// Whether it's a device's clock, rather than the system timer's.
pub fn is_hardware() -> bool {
    #[cfg(CONFIG_NET_PKT_TIMESTAMP)]
    return hardware::clock().is_some();
    #[cfg(not(CONFIG_NET_PKT_TIMESTAMP))]
    false
}

/// The hardware clock it is, if it's one.
#[cfg(CONFIG_NET_PKT_TIMESTAMP)]
pub fn hardware() -> Option<&'static dyn hermes_drivers::ptp_clock::PtpClock> {
    hardware::clock()
}

/// The local time it's steered from, which is never stepped: nanoseconds by the system timer's counter, or the
/// hardware clock's counter, which its rate moves.
pub fn local_nanos() -> i64 {
    #[cfg(CONFIG_NET_PKT_TIMESTAMP)]
    if let Some(clock) = hardware::clock() {
        return clock.local();
    }
    time::cycles_to_nanos(time::cycles()) as i64
}

/// Runs something with the clock held, and the local time as of taking it.
pub fn with<T>(action: impl FnOnce(&mut dyn Clock, i64) -> T) -> T {
    let mut clock = match CLOCK.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(error) => panic!("the PTP clock's lock: {error:?}"),
    };
    #[cfg(CONFIG_NET_PKT_TIMESTAMP)]
    if let Some(device) = hardware::clock() {
        let local = device.local();
        return action(&mut hardware::Hardware(device), local);
    }
    let local = local_nanos();
    action(&mut *clock, local)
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

/// Its rate against nominal, in parts per billion: positive is faster.
pub fn rate_ppb() -> f64 {
    with(|clock, _| clock.rate_ppb())
}

/// Sets its rate, from now on, so that the time doesn't jump, in parts per billion faster than nominal. Zephyr's
/// `ptp_clock_rate_adjust` takes the ratio this is less one, times a billion.
pub fn rate_adjust(ppb: f64) {
    with(|clock, local| clock.set_rate_ppb(local, ppb));
}

/// Sets its rate in parts per million with 16 bits of fraction, as Zephyr's `ptp_clock_adjust_rate` does.
pub fn adjust_rate(scaled_ppm: i64) {
    let ppb = scaled_ppm as f64 * 1000.0 / 65536.0;
    rate_adjust(ppb);
}
