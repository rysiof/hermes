//! A counter over a down counter with one interrupt, which is all that a CMSDK timer or an i8254 is.
//! `hermes_kcore::counter::Segments` decides what it counts next. This holds it to that.

use super::{Callback, Counter, CounterError};
use crate::shared::IrqCell;
use hermes_kcore::counter::{Expiry, Segments};

/// What's needed of the hardware. It's called with interrupts masked.
pub trait DownTimer: Sync {
    /// The fewest ticks it can be loaded with and still interrupt as it should.
    const MIN_LOAD: u64;
    /// The most ticks it can be loaded with.
    const MAX_LOAD: u64;

    fn frequency(&self) -> u64;
    /// Starts it counting `ticks`, then interrupting, whatever it was doing.
    fn run(&self, ticks: u64);
    fn halt(&self);
    /// Ticks since `run`, which may be beyond `load` if that's over and it hasn't been handled.
    fn elapsed(&self, load: u64) -> u64;
    /// True if the period of `load` has ended. The next `run` is what clears that.
    fn period_ended(&self, load: u64) -> bool;
}

struct State {
    segments: Segments,
    running: bool,
    on_alarm: Option<Callback>,
    on_wrap: Option<Callback>,
}

/// One of these per counter, as the static behind its device.
pub struct SegmentCounter<H: DownTimer> {
    hardware: H,
    state: IrqCell<State>,
}

impl<H: DownTimer + Send> SegmentCounter<H> {
    pub const fn new(hardware: H, top: u64) -> Self {
        Self {
            hardware,
            state: IrqCell::new(State {
                segments: Segments::new(top, H::MIN_LOAD, H::MAX_LOAD),
                running: false,
                on_alarm: None,
                on_wrap: None,
            }),
        }
    }

    fn elapsed(&self, state: &State) -> u64 {
        if state.running {
            self.hardware.elapsed(state.segments.load())
        } else {
            0
        }
    }

    /// For the handler. A period can be replaced just as it ends, so that the interrupt has nothing
    /// to do with what's running now, which the hardware has to be asked about.
    pub fn on_interrupt(&self) {
        let (alarm, wrap) = self.state.with(|state| {
            let load = state.segments.load();
            if !state.running || !self.hardware.period_ended(load) {
                return (None, None);
            }
            let over = self.hardware.elapsed(load).saturating_sub(load);
            let Expiry {
                wrapped,
                alarm,
                next_load,
            } = state.segments.on_expiry(over);
            self.hardware.run(next_load);
            (
                if alarm { state.on_alarm.take() } else { None },
                if wrapped { state.on_wrap } else { None },
            )
        });
        if let Some(callback) = wrap {
            callback.call();
        }
        if let Some(callback) = alarm {
            callback.call();
        }
    }
}

impl<H: DownTimer + Send> Counter for SegmentCounter<H> {
    fn start(&self) -> Result<(), CounterError> {
        self.state.with(|state| {
            if !state.running {
                state.running = true;
                self.hardware.run(state.segments.load());
            }
        });
        Ok(())
    }

    fn stop(&self) -> Result<(), CounterError> {
        self.state.with(|state| {
            if state.running {
                let elapsed = self.elapsed(state);
                self.hardware.halt();
                state.segments.stop(elapsed);
                state.running = false;
            }
        });
        Ok(())
    }

    fn read(&self) -> u64 {
        self.state.with(|state| state.segments.read(self.elapsed(state)))
    }

    fn frequency(&self) -> u64 {
        self.hardware.frequency()
    }

    fn top_value(&self) -> u64 {
        self.state.with(|state| state.segments.top())
    }

    fn set_top_value(&self, top: u64, on_wrap: Option<Callback>) -> Result<(), CounterError> {
        self.state.with(|state| {
            let load = state.segments.set_top(top)?;
            state.on_wrap = on_wrap;
            if state.running {
                self.hardware.run(load);
            }
            Ok(())
        })
    }

    fn set_alarm(&self, ticks: u64, callback: fn(usize), arg: usize) -> Result<(), CounterError> {
        self.state.with(|state| {
            let elapsed = self.elapsed(state);
            let load = state.segments.set_alarm(elapsed, ticks)?;
            state.on_alarm = Some(Callback::new(callback, arg));
            if state.running {
                self.hardware.run(load);
            }
            Ok(())
        })
    }

    fn cancel_alarm(&self) -> Result<(), CounterError> {
        self.state.with(|state| {
            if state.segments.alarm_is_set() {
                let elapsed = self.elapsed(state);
                let load = state.segments.cancel_alarm(elapsed);
                if state.running {
                    self.hardware.run(load);
                }
            }
            state.on_alarm = None;
            Ok(())
        })
    }
}
