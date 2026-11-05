//! Timers whose expiry runs C on a thread: hermes.h's and POSIX's `SIGEV_THREAD` and `SIGEV_NONE`, from
//! one table of kernel timers, `CONFIG_POSIX_TIMER_MAX` of them.
//!
//! A kernel timer's expiry function is called in its interrupt with nothing to say which timer it was,
//! so every one here has the same, which wakes this module's thread, and that asks each timer how many
//! times it's expired since it last asked. One more than once is an overrun, as POSIX counts them.

use crate::errno::code;
use crate::time::{self, NANOS_PER_SEC};
use core::ffi::{c_int, c_void};
use hermes::lock::{KCell, KernelGuard};
use hermes::sync::{Semaphore, Timer};
use hermes::time::Timeout;

pub const TIMERS: usize = hermes_config::POSIX_TIMER_MAX as usize;
const THREAD_STACK: usize = hermes_config::DYNAMIC_THREAD_STACK_SIZE as usize;
/// Expiries run ahead of the application's threads, as from a high-priority work queue.
const THREAD_PRIORITY: hermes::Priority = 2;

#[derive(Clone, Copy)]
pub enum Notify {
    /// Nothing: the application asks.
    None,
    Native(unsafe extern "C" fn(*mut c_void), usize),
    /// SIGEV_THREAD's function, and its `sigval`, which is a pointer's size.
    Posix(unsafe extern "C" fn(usize), usize),
}

#[derive(Clone, Copy)]
pub struct Slot {
    pub in_use: bool,
    pub notify: Notify,
    pub clock: c_int,
    /// Overruns at the last expiry delivered.
    pub overrun: c_int,
    /// When it was started, on the monotonic clock, and for how long and how often, all in nanoseconds.
    pub started: i64,
    pub value: i64,
    pub interval: i64,
}

impl Slot {
    const FREE: Self = Self {
        in_use: false,
        notify: Notify::None,
        clock: 0,
        overrun: 0,
        started: 0,
        value: 0,
        interval: 0,
    };

    /// Nanoseconds to its next expiry, or 0 for one that's stopped or done.
    pub fn remaining(&self) -> i64 {
        if self.value == 0 {
            return 0;
        }
        let since = time::monotonic_nanos() - self.started;
        if since < self.value {
            return self.value - since;
        }
        if self.interval == 0 {
            return 0;
        }
        self.interval - (since - self.value) % self.interval
    }
}

pub static SLOTS: KCell<[Slot; TIMERS]> = KCell::new([Slot::FREE; TIMERS]);
static KERNEL: [Timer; TIMERS] = [const { Timer::new(Some(expired)) }; TIMERS];
static WAKE: Semaphore = Semaphore::new(0, 1);
static STARTED: KCell<bool> = KCell::new(false);

fn expired() {
    WAKE.give();
}

fn service() {
    loop {
        WAKE.take(Timeout::Forever).expect("waiting forever can't fail");
        for (index, timer) in KERNEL.iter().enumerate() {
            let count = timer.status();
            if count == 0 {
                continue;
            }
            let notify = {
                let mut guard = KernelGuard::lock();
                let slot = &mut SLOTS.get(&mut guard.token)[index];
                if !slot.in_use {
                    continue;
                }
                slot.overrun = (count - 1).min(i32::MAX as u32) as c_int;
                slot.notify
            };
            match notify {
                Notify::None => {}
                // SAFETY: the function and argument C gave for this timer, as their types say.
                Notify::Native(function, arg) => unsafe { function(arg as *mut c_void) },
                // SAFETY: as above, with the sigval C gave, which is passed as a word.
                Notify::Posix(function, value) => unsafe { function(value) },
            }
        }
    }
}

/// Takes a free timer for `notify`, starting the thread that runs expiries if it isn't yet.
pub fn create(notify: Notify, clock: c_int) -> Result<usize, c_int> {
    let start = {
        let mut guard = KernelGuard::lock();
        core::mem::replace(STARTED.get(&mut guard.token), true)
    };
    if !start {
        match hermes::thread::dynamic::spawn(THREAD_STACK, THREAD_PRIORITY, service) {
            // It never ends, so nothing joins it.
            Ok(thread) => drop(thread),
            Err(_) => {
                let mut guard = KernelGuard::lock();
                *STARTED.get(&mut guard.token) = false;
                return Err(code::EAGAIN);
            }
        }
    }
    let mut guard = KernelGuard::lock();
    let slots = SLOTS.get(&mut guard.token);
    let index = slots.iter().position(|slot| !slot.in_use).ok_or(code::EAGAIN)?;
    slots[index] = Slot {
        in_use: true,
        notify,
        clock,
        ..Slot::FREE
    };
    Ok(index)
}

fn check(index: usize) -> Result<(), c_int> {
    let mut guard = KernelGuard::lock();
    match SLOTS.get(&mut guard.token).get(index) {
        Some(slot) if slot.in_use => Ok(()),
        _ => Err(code::EINVAL),
    }
}

/// Starts it, first after `value` and then every `interval`, in nanoseconds, or stops it for a `value`
/// of 0. What it says of the time before, for `timer_settime`'s `old`.
pub fn set(index: usize, value: i64, interval: i64) -> Result<(i64, i64), c_int> {
    check(index)?;
    let old = {
        let mut guard = KernelGuard::lock();
        let slot = &mut SLOTS.get(&mut guard.token)[index];
        let old = (slot.remaining(), slot.interval);
        slot.started = time::monotonic_nanos();
        slot.value = value;
        slot.interval = if value == 0 { 0 } else { interval };
        slot.overrun = 0;
        old
    };
    let timer = &KERNEL[index];
    if value == 0 {
        timer.stop();
    } else {
        let micros = |nanos: i64| (nanos as u64).div_ceil(1000);
        timer
            .start_us(micros(value), micros(interval))
            .map_err(|_| code::EAGAIN)?;
    }
    // What expired before this was set is forgotten, as the kernel's start forgets it.
    let _ = timer.status();
    Ok(old)
}

pub fn get(index: usize) -> Result<(i64, i64), c_int> {
    check(index)?;
    let mut guard = KernelGuard::lock();
    let slot = &SLOTS.get(&mut guard.token)[index];
    Ok((slot.remaining(), slot.interval))
}

pub fn overrun(index: usize) -> Result<c_int, c_int> {
    check(index)?;
    let mut guard = KernelGuard::lock();
    Ok(SLOTS.get(&mut guard.token)[index].overrun)
}

pub fn delete(index: usize) -> Result<(), c_int> {
    check(index)?;
    KERNEL[index].stop();
    let mut guard = KernelGuard::lock();
    SLOTS.get(&mut guard.token)[index] = Slot::FREE;
    Ok(())
}

/// hermes.h's handles are the index and one, so that 0 is never one.
fn native_index(timer: c_int) -> usize {
    (timer as usize).wrapping_sub(1)
}

/// # Safety
/// `out` is somewhere C can write a handle, and `expiry` a function of hermes.h's type.
#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_timer_create(
    out: *mut c_int,
    expiry: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
) -> c_int {
    if out.is_null() {
        return -code::EINVAL;
    }
    let notify = match expiry {
        Some(function) => Notify::Native(function, arg as usize),
        None => Notify::None,
    };
    match create(notify, time::CLOCK_MONOTONIC) {
        Ok(index) => {
            // SAFETY: as the caller says.
            unsafe { out.write(index as c_int + 1) };
            0
        }
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn hermes_timer_start(timer: c_int, delay_ms: u32, period_ms: u32) -> c_int {
    let ms = |ms: u32| i64::from(ms) * (NANOS_PER_SEC / 1000);
    // A delay of nothing is as soon as can be, as with the kernel's timer.
    match set(native_index(timer), ms(delay_ms).max(1), ms(period_ms)) {
        Ok(_) => 0,
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn hermes_timer_stop(timer: c_int) -> c_int {
    match set(native_index(timer), 0, 0) {
        Ok(_) => 0,
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn hermes_timer_delete(timer: c_int) -> c_int {
    match delete(native_index(timer)) {
        Ok(()) => 0,
        Err(error) => -error,
    }
}
