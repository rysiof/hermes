//! A task watchdog, after Zephyr's `subsys/task_wdt`: many software channels, each fed by its own
//! thread, on one kernel timer and optionally one hardware watchdog.
//!
//! ```ignore
//! let channel = task_wdt::add(500, None)?;       // no callback: a missed feed resets the machine
//! loop {
//!     do_some_work();
//!     task_wdt::feed(channel)?;
//! }
//! ```
//!
//! A channel that misses its time gets its callback, from the timer's interrupt with the kernel lock
//! held, like any `Timer`, or without one, a cold reset. It stays quiet after that until it's fed or
//! deleted, and the others are still timed.
//!
//! The timer is a kernel timer, so all this stops if interrupts do. That's what a hardware watchdog
//! is for: [`init`] with one and the timer feeds it every `CONFIG_TASK_WDT_MIN_TIMEOUT` ms, as long as
//! nothing is late. So it resets the machine if the timer stops, and if a callback does nothing about
//! a late channel.

use crate::ResetKind;
use crate::boot;
use crate::lock::{KCell, KernelGuard};
use crate::sync::{Timer, TimerError};
use crate::time;
use hermes_drivers::timer::{SysTimer, TICK_HZ, Timer as _};
pub use hermes_kcore::task_wdt::Channel;
use hermes_kcore::task_wdt::{AddError, Table};

const CHANNELS: usize = hermes_config::TASK_WDT_CHANNELS as usize;
const FEED_EVERY_MS: u32 = hermes_config::TASK_WDT_MIN_TIMEOUT;
const HW_TIMEOUT_MS: u32 = FEED_EVERY_MS + hermes_config::TASK_WDT_HW_FALLBACK_DELAY;

/// What this needs of a hardware watchdog.
pub trait HwWatchdog: Sync {
    /// Starts it, so that it resets the machine unless fed within `timeout_ms`.
    fn start(&self, timeout_ms: u32) -> Result<(), i32>;
    fn feed(&self);
}

/// The board's watchdog, once [`init_with_device`] has it, and the channel it got there.
static DEVICE: KCell<Option<(&'static dyn crate::watchdog::Watchdog, usize)>> = KCell::new(None);

struct DeviceWatchdog;

impl HwWatchdog for DeviceWatchdog {
    fn start(&self, timeout_ms: u32) -> Result<(), i32> {
        use crate::watchdog::{Action, Window};
        let watchdog = {
            let mut guard = KernelGuard::lock();
            DEVICE.get(&mut guard.token).map(|(watchdog, _)| watchdog).ok_or(-1)?
        };
        let channel = watchdog
            .install_timeout(Window::up_to(timeout_ms), Action::Reset)
            .map_err(|_| -2)?;
        watchdog.setup().map_err(|_| -3)?;
        let mut guard = KernelGuard::lock();
        *DEVICE.get(&mut guard.token) = Some((watchdog, channel));
        Ok(())
    }

    fn feed(&self) {
        let device = {
            let mut guard = KernelGuard::lock();
            *DEVICE.get(&mut guard.token)
        };
        if let Some((watchdog, channel)) = device {
            // If this fails the watchdog goes unfed and resets the machine, which is the point.
            let _ = watchdog.feed(channel);
        }
    }
}

/// As [`init`], with a watchdog device of the board's as the hardware. If interrupts stop, so does
/// the timer feeding it, and it resets the machine.
pub fn init_with_device(watchdog: &'static dyn crate::watchdog::Watchdog) -> Result<(), TaskWdtError> {
    {
        let mut guard = KernelGuard::lock();
        *DEVICE.get(&mut guard.token) = Some((watchdog, 0));
    }
    init(Some(&DeviceWatchdog))
}

/// Why something couldn't be done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskWdtError {
    /// `CONFIG_TASK_WDT_CHANNELS` are in use.
    NoChannels,
    /// A timeout of zero can't be met.
    ZeroTimeout,
    /// The channel has been deleted.
    Stale,
    /// `CONFIG_MAX_TIMERS` others have been started, and there's none for this.
    NoTimer,
    /// [`init`] was too late: it has to come before the first channel, and once only.
    AlreadyStarted,
    /// The hardware wouldn't start, for this reason.
    Hardware(i32),
}

impl From<hermes_kcore::task_wdt::Stale> for TaskWdtError {
    fn from(_: hermes_kcore::task_wdt::Stale) -> Self {
        Self::Stale
    }
}

impl From<TimerError> for TaskWdtError {
    fn from(_: TimerError) -> Self {
        Self::NoTimer
    }
}

struct State {
    table: Table<CHANNELS>,
    callbacks: [Option<fn(Channel)>; CHANNELS],
    hardware: Option<&'static dyn HwWatchdog>,
    started: bool,
}

static STATE: KCell<State> = KCell::new(State {
    table: Table::new(),
    callbacks: [None; CHANNELS],
    hardware: None,
    started: false,
});

static TIMER: Timer = Timer::new(Some(on_timer));

/// Hands the hardware watchdog over and starts it, if there's one. Optional without one, and with one
/// it has to come before any channels, so that nothing's ever watched by half of this.
pub fn init(hardware: Option<&'static dyn HwWatchdog>) -> Result<(), TaskWdtError> {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    if state.started {
        return Err(TaskWdtError::AlreadyStarted);
    }
    if let Some(hardware) = hardware {
        hardware.start(HW_TIMEOUT_MS).map_err(TaskWdtError::Hardware)?;
    }
    state.hardware = hardware;
    state.started = true;
    set_timer(&mut guard)?;
    Ok(())
}

fn ms_until(now: u64, at: u64) -> u64 {
    // Rounded up, as going off early only means looking and setting it again, but this way it
    // doesn't take two goes each time.
    at.saturating_sub(now).saturating_mul(1000).div_ceil(TICK_HZ)
}

/// Sets the timer for when it's next needed, or stops it if it isn't.
fn set_timer(guard: &mut KernelGuard) -> Result<(), TimerError> {
    let now = SysTimer::now();
    let state = STATE.get(&mut guard.token);
    let feed_every = state.hardware.map(|_| time::millis_to_ticks(u64::from(FEED_EVERY_MS)));
    match state.table.wake_at(now, feed_every) {
        Some(at) => TIMER.start(ms_until(now, at), 0),
        None => {
            TIMER.stop();
            Ok(())
        }
    }
}

fn feed_hardware(guard: &mut KernelGuard) {
    let state = STATE.get(&mut guard.token);
    if state.table.all_on_time()
        && let Some(hardware) = state.hardware
    {
        hardware.feed();
    }
}

/// The timer's interrupt, with the kernel lock already held.
fn on_timer() {
    let mut guard = KernelGuard::lock();
    let now = SysTimer::now();
    // No borrow's held across a callback, which is free to feed or delete channels.
    loop {
        let state = STATE.get(&mut guard.token);
        let Some(channel) = state.table.take_missed(now) else {
            break;
        };
        match state.callbacks[channel.index()] {
            Some(callback) => callback(channel),
            None => boot::sys_reboot(ResetKind::Cold),
        }
    }
    feed_hardware(&mut guard);
    set_timer(&mut guard).expect("this timer already has its slot");
}

/// Adds a channel, which has to be fed at least every `timeout_ms` from now on. If it isn't, it gets
/// `callback`, or the machine gets a cold reset if there's none.
pub fn add(timeout_ms: u32, callback: Option<fn(Channel)>) -> Result<Channel, TaskWdtError> {
    let mut guard = KernelGuard::lock();
    let now = SysTimer::now();
    let period = time::millis_to_ticks(u64::from(timeout_ms));
    let state = STATE.get(&mut guard.token);
    let channel = state.table.add(now, period).map_err(|error| match error {
        AddError::NoChannels => TaskWdtError::NoChannels,
        AddError::ZeroTimeout => TaskWdtError::ZeroTimeout,
    })?;
    state.callbacks[channel.index()] = callback;
    state.started = true;
    if let Err(error) = set_timer(&mut guard) {
        // Nothing would ever time it, so it can't be said to exist.
        let _ = STATE.get(&mut guard.token).table.delete(channel);
        return Err(error.into());
    }
    Ok(channel)
}

/// Gives a channel another whole timeout. Safe from an interrupt handler.
pub fn feed(channel: Channel) -> Result<(), TaskWdtError> {
    let mut guard = KernelGuard::lock();
    let now = SysTimer::now();
    let fed = STATE.get(&mut guard.token).table.feed(channel, now)?;
    // The timer is left set for now, as it's going to look and set itself again anyway, unless this
    // channel had gone quiet, and it's the only one or the timer has further to go than this.
    if fed.revived {
        set_timer(&mut guard).expect("this timer already has its slot");
    }
    feed_hardware(&mut guard);
    Ok(())
}

/// Ends a channel, for good. Its handle means nothing after this.
pub fn delete(channel: Channel) -> Result<(), TaskWdtError> {
    let mut guard = KernelGuard::lock();
    STATE.get(&mut guard.token).table.delete(channel)?;
    set_timer(&mut guard).expect("this timer already has its slot");
    feed_hardware(&mut guard);
    Ok(())
}
