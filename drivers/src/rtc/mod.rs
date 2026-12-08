//! Real-time clocks, as Zephyr's `rtc` class has them: calendar time that goes on whatever else
//! happens, and an alarm where the hardware has one. Calendars themselves are `hermes_kcore::calendar`.
//!
//! ```ignore
//! let rtc = hermes::rtc::get("rtc0").unwrap();
//! rtc.set_time(&DateTime::new(2024, 2, 29, 12, 0, 0))?;
//! rtc.set_alarm(&DateTime::new(2024, 2, 29, 12, 0, 5), on_alarm, 0)?;
//! ```

use crate::shared::{Callback, IrqCell};
use hermes_kcore::calendar::seconds_until;
pub use hermes_kcore::calendar::{DateTime, RtcError};

/// A real-time clock. A device of this class has `&'static dyn Rtc` as its `api`.
pub trait Rtc: Sync {
    /// The time now, or `TimeUnset` if the hardware holds something that isn't a time.
    fn get_time(&self) -> Result<DateTime, RtcError>;
    /// Sets the time. A set alarm stays set for the same moment on the new calendar.
    fn set_time(&self, time: &DateTime) -> Result<(), RtcError>;
    /// Calls `callback(arg)` once, from an interrupt, when `at` comes. There's one alarm at a time,
    /// and a new one replaces it. A time already gone is refused, as is one the hardware can't say.
    fn set_alarm(&self, _at: &DateTime, _callback: fn(usize), _arg: usize) -> Result<(), RtcError> {
        Err(RtcError::NotSupported)
    }
    /// Forgets the alarm, if there is one. Once this returns, it won't be called.
    fn cancel_alarm(&self) -> Result<(), RtcError> {
        Err(RtcError::NotSupported)
    }
}

/// Hardware that counts seconds and compares them, which is most of it. All the calendar work is
/// then in one place, in [`Rtc`] below.
pub trait SecondsClock: Sync {
    /// The most seconds since 1970 it can hold.
    const MAX_SECONDS: u64;

    fn alarm_slot(&self) -> &AlarmSlot;
    fn seconds(&self) -> u64;
    fn set_seconds(&self, seconds: u64);
    /// Starts comparing against `seconds`, with the interrupt on.
    fn arm(&self, seconds: u64);
    /// Stops comparing, with the interrupt off.
    fn disarm(&self);
}

/// Who an alarm's for.
pub struct AlarmSlot(IrqCell<Option<Callback>>);

impl AlarmSlot {
    pub const fn new() -> Self {
        Self(IrqCell::new(None))
    }

    /// For the handler: the alarm's time has come, and it's only called the once.
    pub fn fire(&self) {
        if let Some(callback) = self.0.with(|slot| slot.take()) {
            callback.call();
        }
    }

    fn set(&self, callback: Option<Callback>) {
        self.0.with(|slot| *slot = callback);
    }
}

impl Default for AlarmSlot {
    fn default() -> Self {
        Self::new()
    }
}

fn hardware_seconds<T: SecondsClock>(time: &DateTime) -> Result<u64, RtcError> {
    let seconds = time.to_unix().ok_or(RtcError::InvalidTime)?;
    if seconds > T::MAX_SECONDS {
        return Err(RtcError::OutOfRange);
    }
    Ok(seconds)
}

impl<T: SecondsClock> Rtc for T {
    fn get_time(&self) -> Result<DateTime, RtcError> {
        DateTime::from_unix(self.seconds()).ok_or(RtcError::TimeUnset)
    }

    fn set_time(&self, time: &DateTime) -> Result<(), RtcError> {
        self.set_seconds(hardware_seconds::<T>(time)?);
        Ok(())
    }

    fn set_alarm(&self, at: &DateTime, callback: fn(usize), arg: usize) -> Result<(), RtcError> {
        let seconds = hardware_seconds::<T>(at)?;
        seconds_until(&self.get_time()?, at)?;
        // Off first, so that the old alarm can't take the new one's callback.
        self.disarm();
        self.alarm_slot().set(Some(Callback::new(callback, arg)));
        self.arm(seconds);
        Ok(())
    }

    fn cancel_alarm(&self) -> Result<(), RtcError> {
        self.disarm();
        self.alarm_slot().set(None);
        Ok(())
    }
}

#[cfg(CONFIG_RTC_DS1307)]
pub mod ds1307;
#[cfg(CONFIG_RTC_GOLDFISH)]
pub mod goldfish;
#[cfg(CONFIG_RTC_MC146818)]
pub mod mc146818;
#[cfg(CONFIG_RTC_PL031)]
pub mod pl031;
#[cfg(CONFIG_RTC_SIM)]
pub mod sim;
