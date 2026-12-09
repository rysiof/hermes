//! Hardware counters, as Zephyr's `counter` class has them: count up to a top value and wrap, with
//! a callback on wrapping, and an alarm. What's beneath each may be quite different.
//!
//! ```ignore
//! let counter = hermes::counter::get("timer0").unwrap();
//! counter.start()?;
//! counter.set_alarm(counter.frequency() / 10, on_alarm, 0)?;     // in 100 ms
//! counter.set_top_value(1000, Some(Callback::new(on_wrap, 0)))?;
//! ```

pub use crate::shared::Callback;
pub use hermes_kcore::counter::CounterError;

/// A counter. A device of this class has `&'static dyn Counter` as its `api`. Callbacks run from
/// its interrupt. A new counter hasn't started.
pub trait Counter: Sync {
    /// Starts counting, from wherever it had got to.
    fn start(&self) -> Result<(), CounterError>;
    /// Stops counting. The count and any alarm wait for it to start again.
    fn stop(&self) -> Result<(), CounterError>;
    /// The count, from 0 to the top value.
    fn read(&self) -> u64;
    /// Ticks per second.
    fn frequency(&self) -> u64;
    /// The last value before it wraps to zero.
    fn top_value(&self) -> u64;
    /// Changes the top value, starting again from zero, and says who to tell on each wrap. Refused
    /// while an alarm is set, as what it means would change.
    fn set_top_value(&self, top: u64, on_wrap: Option<Callback>) -> Result<(), CounterError>;
    /// Calls `callback(arg)` once, `ticks` of its counting from now, which is up to the top value.
    /// There's one alarm at a time. A very short one may be late, and comes as soon as it can.
    fn set_alarm(&self, ticks: u64, callback: fn(usize), arg: usize) -> Result<(), CounterError>;
    /// Forgets the alarm, if there is one. Once this returns, it won't be called.
    fn cancel_alarm(&self) -> Result<(), CounterError>;
}

/// A down counter with an interrupt, to be made into a [`Counter`] by [`segmented::SegmentCounter`].
#[cfg(any(CONFIG_COUNTER_CMSDK_TIMER, CONFIG_COUNTER_I8254, CONFIG_COUNTER_SIM))]
pub mod segmented;

#[cfg(CONFIG_COUNTER_CMOS)]
pub mod cmos;
#[cfg(CONFIG_COUNTER_CMSDK_DUALTIMER)]
pub mod cmsdk_dualtimer;
#[cfg(CONFIG_COUNTER_CMSDK_TIMER)]
pub mod cmsdk_timer;
#[cfg(CONFIG_COUNTER_HPET)]
pub mod hpet;
#[cfg(CONFIG_COUNTER_I8254)]
pub mod i8254;
#[cfg(CONFIG_COUNTER_NRF_TIMER)]
pub mod nrf_timer;
#[cfg(CONFIG_COUNTER_SIM)]
pub mod sim;
