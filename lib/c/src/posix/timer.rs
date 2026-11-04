//! `POSIX_TIMERS`: `timer_create` and the rest, on `crate::timer`'s table, for `SIGEV_NONE` and
//! `SIGEV_THREAD`. There are no signals, so `SIGEV_SIGNAL` is refused with ENOTSUP.

use crate::errno::{self, code};
use crate::time::{self, CLOCK_MONOTONIC, CLOCK_REALTIME, Timespec};
use crate::timer::{self, Notify};
use core::ffi::{c_int, c_void};

const SIGEV_SIGNAL: c_int = 0;
const SIGEV_NONE: c_int = 1;
const SIGEV_THREAD: c_int = 2;
const TIMER_ABSTIME: c_int = 1;

#[repr(C)]
struct Sigevent {
    sigev_notify: c_int,
    sigev_signo: c_int,
    sigev_value: usize,
    sigev_notify_function: Option<unsafe extern "C" fn(usize)>,
    sigev_notify_attributes: *mut c_void,
}

#[repr(C)]
struct Itimerspec {
    it_interval: Timespec,
    it_value: Timespec,
}

/// # Safety
/// `event` is null or a `struct sigevent` C can read, and `out` somewhere it can write a `timer_t`.
#[unsafe(no_mangle)]
unsafe extern "C" fn timer_create(clock: c_int, event: *const Sigevent, out: *mut c_int) -> c_int {
    if clock != CLOCK_REALTIME && clock != CLOCK_MONOTONIC {
        return errno::fail(code::EINVAL);
    }
    if out.is_null() {
        return errno::fail(code::EINVAL);
    }
    let notify = if event.is_null() {
        // POSIX's default is SIGALRM, a signal, which isn't here.
        return errno::fail(code::ENOTSUP);
    } else {
        // SAFETY: as the caller says.
        let event = unsafe { &*event };
        match event.sigev_notify {
            SIGEV_NONE => Notify::None,
            SIGEV_THREAD => match event.sigev_notify_function {
                Some(function) => Notify::Posix(function, event.sigev_value),
                None => return errno::fail(code::EINVAL),
            },
            SIGEV_SIGNAL => return errno::fail(code::ENOTSUP),
            _ => return errno::fail(code::EINVAL),
        }
    };
    match timer::create(notify, clock) {
        Ok(index) => {
            // SAFETY: as the caller says.
            unsafe { out.write(index as c_int) };
            0
        }
        Err(error) => errno::fail(error),
    }
}

#[unsafe(no_mangle)]
extern "C" fn timer_delete(timer: c_int) -> c_int {
    match timer::delete(timer as usize) {
        Ok(()) => 0,
        Err(error) => errno::fail(error),
    }
}

fn clock_of(index: usize) -> Option<c_int> {
    let mut guard = hermes::lock::KernelGuard::lock();
    timer::SLOTS
        .get(&mut guard.token)
        .get(index)
        .filter(|slot| slot.in_use)
        .map(|slot| slot.clock)
}

/// # Safety
/// `value` is an `itimerspec` C can read, and `old` null or one it can write.
#[unsafe(no_mangle)]
unsafe extern "C" fn timer_settime(
    timer: c_int,
    flags: c_int,
    value: *const Itimerspec,
    old: *mut Itimerspec,
) -> c_int {
    let index = timer as usize;
    let Some(clock) = clock_of(index) else {
        return errno::fail(code::EINVAL);
    };
    if value.is_null() {
        return errno::fail(code::EINVAL);
    }
    // SAFETY: as the caller says.
    let value = unsafe { &*value };
    let (Some(mut first), Some(interval)) = (value.it_value.nanos(), value.it_interval.nanos()) else {
        return errno::fail(code::EINVAL);
    };
    if first < 0 || interval < 0 {
        return errno::fail(code::EINVAL);
    }
    if flags & TIMER_ABSTIME != 0 && first != 0 {
        // A time that's passed expires at once, as POSIX says.
        first = (first - time::now(clock).unwrap_or(first)).max(1);
    }
    match timer::set(index, first, interval) {
        Ok((remaining, interval)) => {
            if !old.is_null() {
                // SAFETY: as the caller says.
                unsafe {
                    old.write(Itimerspec {
                        it_interval: Timespec::from_nanos(interval),
                        it_value: Timespec::from_nanos(remaining),
                    })
                };
            }
            0
        }
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// `value` is somewhere C can write an `itimerspec`.
#[unsafe(no_mangle)]
unsafe extern "C" fn timer_gettime(timer: c_int, value: *mut Itimerspec) -> c_int {
    if value.is_null() {
        return errno::fail(code::EINVAL);
    }
    match timer::get(timer as usize) {
        Ok((remaining, interval)) => {
            // SAFETY: as the caller says.
            unsafe {
                value.write(Itimerspec {
                    it_interval: Timespec::from_nanos(interval),
                    it_value: Timespec::from_nanos(remaining),
                })
            };
            0
        }
        Err(error) => errno::fail(error),
    }
}

#[unsafe(no_mangle)]
extern "C" fn timer_getoverrun(timer: c_int) -> c_int {
    match timer::overrun(timer as usize) {
        Ok(overrun) => overrun,
        Err(error) => errno::fail(error),
    }
}
