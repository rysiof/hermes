//! CAN controllers. What's the same for all of them is here and in `hermes_kcore::can`: frames, filters,
//! and who's sent to. Each driver gives a `CanChip`, and how it's reached.
//!
//! The chip's behind an `IrqCell`, so each thing done with it is one short step with interrupts masked,
//! and a handler can always get at it. Waiting for a frame to go is between steps. A whole send also has
//! `sending`, for other senders. A callback runs with nothing held, so it can send: if someone
//! else is sending, it gets `Busy`, as it can't wait.

use crate::bus::{BusLock, IrqCell};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use hermes_arch::Cpu;
use hermes_arch_api::Arch;
use hermes_kcore::can::{
    CanChip, CanController, CanError, Capabilities, ErrorCounts, Filter, FilterId, FilterTable, Frame, Mode, RxHandler,
    State, Timing,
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
#[cfg(CONFIG_CAN_XLNX_CANFD)]
pub mod xlnx_canfd;

/// How to find a controller, by its class alone.
pub type CanRef = &'static (dyn CanController + Sync);

/// How many looks at the chip before a frame hasn't got on the bus. Counted rather than timed, as a
/// host that's stalled would otherwise make a frame late, and there's no clock this far down.
const SEND_POLLS: u32 = 1_000_000;

unsafe extern "Rust" {
    /// Holds off switching threads on this CPU while frames are handed on, or lets it go: see `drain`.
    safe fn hermes_bus_hold_switches(hold: bool);
}

pub struct Controller<C> {
    chip: IrqCell<C>,
    sending: BusLock<()>,
    filters: IrqCell<FilterTable>,
    core_clock: u32,
    overruns: AtomicU32,
    /// Whether CAN FD frames are for sending and keeping.
    fd: AtomicBool,
    /// Whether a drain's handing frames on, which another mustn't overtake.
    draining: IrqCell<Draining>,
}

impl<C: CanChip + Send> Controller<C> {
    pub const fn new(chip: C, core_clock: u32) -> Self {
        Self {
            chip: IrqCell::new(chip),
            sending: BusLock::new(()),
            filters: IrqCell::new(FilterTable::new()),
            core_clock,
            overruns: AtomicU32::new(0),
            fd: AtomicBool::new(false),
            draining: IrqCell::new(Draining {
                active: false,
                again: false,
            }),
        }
    }

    pub fn init(&self) -> Result<(), CanError> {
        self.chip.with(|chip| chip.init())
    }

    fn deliver(&self, frame: &Frame) {
        // A node that's not in FD mode has no use for them.
        if frame.is_fd() && !self.fd.load(Ordering::Relaxed) {
            return;
        }
        let frame = &self.stamped(frame);
        let mut next = 0;
        while let Some((handler, arg, after)) = self.filters.with(|filters| filters.next_match(frame, next)) {
            handler(frame, arg);
            next = after;
        }
    }

    /// The time a frame came, as Zephyr's `CONFIG_CAN_RX_TIMESTAMP` has it: the controller's own, if it keeps
    /// one, and otherwise the kernel's ticks when it was taken out.
    fn stamped(&self, frame: &Frame) -> Frame {
        if !cfg!(CONFIG_CAN_RX_TIMESTAMP) {
            return frame.with_timestamp(0);
        }
        if self.chip.with(|chip| chip.capabilities().rx_timestamp) {
            return *frame;
        }
        use crate::timer::Timer;
        frame.with_timestamp(crate::timer::SysTimer::now() as u16)
    }

    /// Every frame in the hardware goes to who wants it. What to call from an interrupt.
    ///
    /// Frames go to their filters in the order they came. So a drain from a thread, as `send` and `poll`
    /// do, masks interrupts until it's done, as otherwise the interrupt's could take the next frame out
    /// and hand it on before this hands on the one it's holding, and a transport protocol would see a
    /// gap. A drain that finds another going, from a handler that sends inside it or on another CPU, leaves
    /// what's come to that one, which goes round again for it.
    ///
    /// Nor may a thread's drain be switched away from while it's handing frames on, which a filter's waking
    /// a thread that comes first would do: a drain after it would then leave what's come to one that isn't
    /// running, and a loopback controller's frames, sent meanwhile, would fill it and go nowhere. So it
    /// holds off switching until it's done, and the thread woken runs then.
    pub fn drain(&self) {
        hermes_bus_hold_switches(true);
        let key = Cpu::irq_lock();
        // Somebody's at it already, on this CPU underneath or on another: they'll go round again.
        if self.draining.with(|draining| {
            draining.again = draining.active;
            core::mem::replace(&mut draining.active, true)
        }) {
            Cpu::irq_unlock(key);
            hermes_bus_hold_switches(false);
            return;
        }
        loop {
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
            let finished = self.draining.with(|draining| {
                let finished = !core::mem::take(&mut draining.again);
                draining.active = !finished;
                finished
            });
            if finished {
                break;
            }
        }
        Cpu::irq_unlock(key);
        hermes_bus_hold_switches(false);
    }
}

/// Whether a drain's handing frames on, and whether another wanted to meanwhile.
struct Draining {
    active: bool,
    again: bool,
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
        if frame.is_fd() && !self.fd.load(Ordering::Relaxed) {
            return Err(CanError::Unsupported);
        }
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

    fn capabilities(&self) -> Capabilities {
        let chip = self.chip.with(|chip| chip.capabilities());
        Capabilities {
            fd: chip.fd && cfg!(CONFIG_CAN_FD_MODE),
            rx_timestamp: cfg!(CONFIG_CAN_RX_TIMESTAMP),
            ..chip
        }
    }

    fn data_timing_min(&self) -> Option<Timing> {
        self.chip
            .with(|chip| chip.data_timing_min())
            .filter(|_| cfg!(CONFIG_CAN_FD_MODE))
    }

    fn data_timing_max(&self) -> Option<Timing> {
        self.chip
            .with(|chip| chip.data_timing_max())
            .filter(|_| cfg!(CONFIG_CAN_FD_MODE))
    }

    fn set_timing_data(&self, timing: &Timing) -> Result<(), CanError> {
        if !cfg!(CONFIG_CAN_FD_MODE) {
            return Err(CanError::Unsupported);
        }
        self.chip.with(|chip| chip.set_data_timing(timing))
    }

    fn set_fd_mode(&self, on: bool) -> Result<(), CanError> {
        if on && !cfg!(CONFIG_CAN_FD_MODE) {
            return Err(CanError::Unsupported);
        }
        self.chip.with(|chip| chip.set_fd(on))?;
        self.fd.store(on, Ordering::Relaxed);
        Ok(())
    }
}
