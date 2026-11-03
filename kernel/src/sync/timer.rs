//! Kernel timers: a function run after a delay, or over and over, from the timer interrupt.
//!
//! These use the thread timeouts' queue, so there's no single-threaded version: without threads,
//! `DelayableWork` and `sleep` are what there is.

use crate::lock::{KCell, KernelGuard};
use crate::sync::WaitError;
use crate::thread::{self, WaitData, WaitList};
use crate::time::{self, Timeout};
use hermes_drivers::timer::{SysTimer, Timer as _};

const SLOTS: usize = hermes_config::MAX_TIMERS as usize;

/// Which timer has which slot in the kernel's timeout queue. A timer keeps its slot once it has
/// one, as there's no way for a static timer to stop existing.
static TABLE: KCell<[Option<&'static Timer>; SLOTS]> = KCell::new([None; SLOTS]);

/// Why a timer couldn't be started.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TimerError {
    /// `CONFIG_MAX_TIMERS` others have been started before.
    NoSlots,
}

struct Inner {
    slot: Option<u16>,
    running: bool,
    period: u64,
    deadline: u64,
    /// Expiries nobody has asked about yet.
    count: u32,
}

/// Runs `expiry`, if it has one, in the timer's interrupt. Like any interrupt handler it can't
/// block. The kernel lock is held throughout, so it should be short, and may start and stop timers.
pub struct Timer {
    expiry: Option<fn()>,
    inner: KCell<Inner>,
    waiters: KCell<WaitList>,
}

impl Timer {
    pub const fn new(expiry: Option<fn()>) -> Self {
        Self {
            expiry,
            inner: KCell::new(Inner {
                slot: None,
                running: false,
                period: 0,
                deadline: 0,
                count: 0,
            }),
            waiters: KCell::new(WaitList::new()),
        }
    }

    /// Starts or restarts it: first after `delay_ms`, and then each `period_ms`, or only once if
    /// that's zero. Periods are kept to from each deadline, so it doesn't drift by the time taken
    /// to get to it. Any expiries not yet asked about are forgotten.
    pub fn start(&'static self, delay_ms: u64, period_ms: u64) -> Result<(), TimerError> {
        self.start_ticks(time::millis_to_ticks(delay_ms), time::millis_to_ticks(period_ms))
    }

    /// As [`Timer::start`], in microseconds, each rounded up to whole ticks: so a period shorter than
    /// a tick is one, and one between two ticks is the longer. See [`crate::time`].
    pub fn start_us(&'static self, delay_us: u64, period_us: u64) -> Result<(), TimerError> {
        self.start_ticks(time::micros_to_ticks(delay_us), time::micros_to_ticks(period_us))
    }

    /// As [`Timer::start`], in ticks. A delay of none is one.
    pub fn start_ticks(&'static self, delay: u64, period: u64) -> Result<(), TimerError> {
        let mut guard = KernelGuard::lock();
        let slot = self.slot(&mut guard)?;
        let now = SysTimer::now();
        let deadline = now.saturating_add(delay.max(1));
        let inner = self.inner.get(&mut guard.token);
        inner.running = true;
        inner.period = period;
        inner.deadline = deadline;
        inner.count = 0;
        thread::kernel(&mut guard).arm_timer_at(slot, deadline);
        Ok(())
    }

    fn slot(&'static self, guard: &mut KernelGuard) -> Result<usize, TimerError> {
        if let Some(slot) = self.inner.get(&mut guard.token).slot {
            return Ok(slot as usize);
        }
        let table = TABLE.get(&mut guard.token);
        let slot = table.iter().position(Option::is_none).ok_or(TimerError::NoSlots)?;
        table[slot] = Some(self);
        self.inner.get(&mut guard.token).slot = Some(slot as u16);
        Ok(slot)
    }

    /// Stops it, and wakes those waiting for it to expire.
    pub fn stop(&'static self) {
        let mut guard = KernelGuard::lock();
        let inner = self.inner.get(&mut guard.token);
        inner.running = false;
        inner.count = 0;
        if let Some(slot) = inner.slot {
            thread::kernel(&mut guard).cancel_timer(slot as usize);
        }
        self.wake_waiters(&mut guard, 0);
    }

    /// How many times it has expired since this was last asked, or since it was started.
    pub fn status(&'static self) -> u32 {
        let mut guard = KernelGuard::lock();
        core::mem::take(&mut self.inner.get(&mut guard.token).count)
    }

    /// Waits for it to expire, unless it already has since this was last asked, and says how many
    /// times it has. If it's not running there's nothing to wait for, and this says what's
    /// happened since last asked, which can be nothing. So can being stopped while waiting.
    pub fn wait(&'static self, timeout: Timeout) -> Result<u32, WaitError> {
        let mut guard = KernelGuard::lock();
        let inner = self.inner.get(&mut guard.token);
        if inner.count > 0 || !inner.running {
            return Ok(core::mem::take(&mut inner.count));
        }
        thread::wait_with(guard, &self.waiters, timeout, WaitData::NONE).map(|data| data.a)
    }

    /// True if it's going to expire again.
    pub fn is_running(&'static self) -> bool {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).running
    }

    fn wake_waiters(&'static self, guard: &mut KernelGuard, count: u32) {
        let waiters = self.waiters.get(&mut guard.token) as *mut WaitList;
        let k = thread::kernel(guard);
        let mut woken = false;
        // SAFETY: from a live KCell, with the lock held for all of this.
        while let Some(waiter) = k.first_waiter(unsafe { &*waiters }) {
            k.set_wait_data(
                waiter,
                WaitData {
                    a: count,
                    ..WaitData::NONE
                },
            );
            // SAFETY: as above.
            k.wake_waiter(unsafe { &mut *waiters }, waiter);
            woken = true;
        }
        if woken {
            thread::reschedule_unless_isr();
        }
    }
}

/// A timer's time came. Called from the timer's interrupt, with the lock held.
pub(crate) fn expired(guard: &mut KernelGuard, slot: usize) {
    let timer = TABLE.get(&mut guard.token)[slot].expect("an armed slot has a timer");
    let inner = timer.inner.get(&mut guard.token);
    inner.count = inner.count.saturating_add(1);
    if inner.period > 0 {
        inner.deadline = inner.deadline.saturating_add(inner.period);
        let deadline = inner.deadline;
        thread::kernel(guard).arm_timer_at(slot, deadline);
    } else {
        inner.running = false;
    }
    // If anyone's waiting it's because the count was zero, so it's now one and belongs to them.
    let waiting = !timer.waiters.get(&mut guard.token).is_empty();
    if waiting {
        let count = core::mem::take(&mut timer.inner.get(&mut guard.token).count);
        timer.wake_waiters(guard, count);
    }
    if let Some(expiry) = timer.expiry {
        expiry();
    }
}
