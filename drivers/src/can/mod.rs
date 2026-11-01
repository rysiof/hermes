//! CAN controllers. What's the same for all of them is here and in `hermes_kcore::can`: frames, filters,
//! and who's sent to. Each driver gives a `CanChip`, and how it's reached.
//!
//! The chip's behind an `IrqCell`, so each thing done with it is one short step with interrupts masked,
//! and a handler can always get at it. Waiting for a frame to go is between steps. A whole send also has
//! `sending`, for other senders. A callback runs with nothing held, so it can send: if someone
//! else is sending, it gets `Busy`, as it can't wait.

use crate::bus::{BusLock, IrqCell};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_kcore::can::{
    CanChip, CanController, CanError, ErrorCounts, Filter, FilterId, FilterTable, Frame, Mode, RxHandler, State, Timing,
};

pub use hermes_kcore::can as core_can;

#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

#[cfg(CONFIG_CAN_KVASER_PCI)]
pub mod kvaser;
#[cfg(CONFIG_CAN_LOOPBACK)]
pub mod loopback;
#[cfg(CONFIG_CAN_XLNX)]
pub mod xlnx;

/// How to find a controller, by its class alone.
pub type CanRef = &'static (dyn CanController + Sync);

/// How many looks at the chip before a frame hasn't got on the bus. Counted rather than timed, as a
/// host that's stalled would otherwise make a frame late, and there's no clock this far down.
const SEND_POLLS: u32 = 1_000_000;

pub struct Controller<C> {
    chip: IrqCell<C>,
    sending: BusLock<()>,
    filters: IrqCell<FilterTable>,
    core_clock: u32,
    overruns: AtomicU32,
}

impl<C: CanChip + Send> Controller<C> {
    pub const fn new(chip: C, core_clock: u32) -> Self {
        Self {
            chip: IrqCell::new(chip),
            sending: BusLock::new(()),
            filters: IrqCell::new(FilterTable::new()),
            core_clock,
            overruns: AtomicU32::new(0),
        }
    }

    pub fn init(&self) -> Result<(), CanError> {
        self.chip.with(|chip| chip.init())
    }

    fn deliver(&self, frame: &Frame) {
        let mut next = 0;
        while let Some((handler, arg, after)) = self.filters.with(|filters| filters.next_match(frame, next)) {
            handler(frame, arg);
            next = after;
        }
    }

    /// Every frame in the hardware goes to who wants it. What to call from an interrupt.
    pub fn drain(&self) {
        loop {
            match self.chip.with(|chip| chip.receive()) {
                Ok(Some(frame)) => self.deliver(&frame),
                // What's there can't be understood, and it's been taken out, so go on to the next.
                Err(_) => {}
                Ok(None) => break,
            }
        }
        self.chip.with(|chip| {
            if chip.take_overrun() {
                self.overruns.fetch_add(1, Ordering::Relaxed);
            }
            // Last, so that one arriving after the look above still interrupts again.
            chip.acknowledge();
        });
    }
}

impl<C: CanChip + Send> CanController for Controller<C> {
    fn core_clock(&self) -> u32 {
        self.core_clock
    }

    fn timing_min(&self) -> Timing {
        self.chip.with(|chip| chip.timing_min())
    }

    fn timing_max(&self) -> Timing {
        self.chip.with(|chip| chip.timing_max())
    }

    fn set_timing(&self, timing: &Timing) -> Result<(), CanError> {
        self.chip.with(|chip| chip.set_timing(timing))
    }

    fn set_mode(&self, mode: Mode) -> Result<(), CanError> {
        self.chip.with(|chip| chip.set_mode(mode))
    }

    fn start(&self) -> Result<(), CanError> {
        self.chip.with(|chip| chip.start())
    }

    fn stop(&self) -> Result<(), CanError> {
        let _no_sends = self.sending.lock().ok_or(CanError::Busy)?;
        self.chip.with(|chip| chip.stop())
    }

    fn send(&self, frame: &Frame) -> Result<(), CanError> {
        let sending = self.sending.lock().ok_or(CanError::Busy)?;
        self.chip.with(|chip| chip.begin_send(frame))?;
        let gone = (0..SEND_POLLS).any(|_| self.chip.with(|chip| chip.send_finished()));
        let result = if gone {
            Ok(())
        } else {
            self.chip.with(|chip| chip.abort_send())?;
            Err(CanError::Timeout)
        };
        drop(sending);
        // A chip with no interrupt, or one that's looped back to itself, has it there by now.
        self.poll();
        result
    }

    fn add_rx_filter(&self, filter: Filter, handler: RxHandler, arg: usize) -> Result<FilterId, CanError> {
        self.filters.with(|filters| filters.add(filter, handler, arg))
    }

    fn remove_rx_filter(&self, id: FilterId) -> Result<(), CanError> {
        self.filters.with(|filters| filters.remove(id))
    }

    fn poll(&self) {
        self.drain();
    }

    fn state(&self) -> Result<(State, ErrorCounts), CanError> {
        Ok(self.chip.with(|chip| chip.state()))
    }

    fn overruns(&self) -> u32 {
        self.overruns.load(Ordering::Relaxed)
    }
}
