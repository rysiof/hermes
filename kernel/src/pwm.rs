//! PWM, as Zephyr's: find a controller by its devicetree label, and say what each channel's to do.
//! A channel that can capture measures what comes in, by a callback, or by [`capture_cycles`] waiting for
//! one measurement, as Zephyr's `pwm_capture_cycles`.

use crate::lock::{KCell, KernelGuard};
use crate::sync::Semaphore;
use crate::time::Timeout;
use hermes_drivers::pwm::PwmRef;
pub use hermes_kcore::pwm::{
    Capture, CaptureCallback, CaptureConfig, CaptureError, CaptureKind, CaptureMode, Polarity, Pwm, PwmError,
};

/// The controller with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<PwmRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<PwmRef>().copied())?
}

/// Why a capture waited for didn't come.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureWaitError {
    /// The controller wouldn't, for this reason.
    Pwm(PwmError),
    /// It came, and was this.
    Capture(CaptureError),
    TimedOut,
    /// As many captures are being waited for as can be at once.
    Busy,
}

impl From<PwmError> for CaptureWaitError {
    fn from(error: PwmError) -> Self {
        CaptureWaitError::Pwm(error)
    }
}

/// Captures that can be waited for at once, across all controllers.
const WAITERS: usize = 4;

struct Waiting {
    taken: [bool; WAITERS],
    results: [Option<Result<Capture, CaptureError>>; WAITERS],
}

static WAITING: KCell<Waiting> = KCell::new(Waiting {
    taken: [false; WAITERS],
    results: [None; WAITERS],
});
static DONE: [Semaphore; WAITERS] = [const { Semaphore::new(0, 1) }; WAITERS];

fn on_capture(_channel: u8, result: Result<Capture, CaptureError>, slot: usize) {
    {
        let mut guard = KernelGuard::lock();
        WAITING.get(&mut guard.token).results[slot] = Some(result);
    }
    DONE[slot].give();
}

/// One measurement of what comes in on `channel`, waiting up to `timeout` for it. The channel's
/// capture is set up for this, so whatever it was set to before is gone.
pub fn capture_cycles(
    device: PwmRef,
    channel: u8,
    kind: CaptureKind,
    polarity: Polarity,
    timeout: Timeout,
) -> Result<Capture, CaptureWaitError> {
    let slot = {
        let mut guard = KernelGuard::lock();
        let waiting = WAITING.get(&mut guard.token);
        let slot = waiting
            .taken
            .iter()
            .position(|taken| !taken)
            .ok_or(CaptureWaitError::Busy)?;
        waiting.taken[slot] = true;
        waiting.results[slot] = None;
        slot
    };
    // A capture that came after an earlier wait gave up mustn't count for this one.
    while DONE[slot].take(Timeout::NoWait).is_ok() {}
    let config = CaptureConfig {
        kind,
        mode: CaptureMode::Single,
        polarity,
    };
    let started = device
        .configure_capture(channel, config, on_capture, slot)
        .and_then(|()| device.enable_capture(channel));
    let waited = match started {
        Ok(()) => DONE[slot].take(timeout).map_err(|_| CaptureWaitError::TimedOut),
        Err(error) => Err(error.into()),
    };
    if started.is_ok() {
        let _ = device.disable_capture(channel);
    }
    let result = {
        let mut guard = KernelGuard::lock();
        let waiting = WAITING.get(&mut guard.token);
        waiting.taken[slot] = false;
        waiting.results[slot].take()
    };
    match (waited, result) {
        // It may have come between giving up and turning it off.
        (_, Some(result)) => result.map_err(CaptureWaitError::Capture),
        (Err(error), None) => Err(error),
        (Ok(()), None) => Err(CaptureWaitError::TimedOut),
    }
}

/// As [`capture_cycles`], in nanoseconds of the controller's clock.
pub fn capture_nanoseconds(
    device: PwmRef,
    channel: u8,
    kind: CaptureKind,
    polarity: Polarity,
    timeout: Timeout,
) -> Result<(Option<u64>, Option<u64>), CaptureWaitError> {
    let rate = device.cycles_per_second(channel)?;
    let capture = capture_cycles(device, channel, kind, polarity, timeout)?;
    let to_ns = |cycles: u32| u64::from(cycles) * 1_000_000_000 / rate.max(1);
    Ok((capture.period.map(to_ns), capture.pulse.map(to_ns)))
}
