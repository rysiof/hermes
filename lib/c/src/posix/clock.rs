//! `POSIX_CLOCK`: the clocks of `crate::time`, and sleeping by them.

use crate::errno::{self, code};
use crate::time::{self, CLOCK_MONOTONIC, CLOCK_REALTIME, NANOS_PER_SEC, Timespec};
use core::ffi::{c_int, c_long};

const TIMER_ABSTIME: c_int = 1;

/// `POSIX_THREAD_CPUTIME`: the calling thread's CPU time, and with `pthread_getcpuclockid`, any thread's,
/// whose clock is this plus its slot.
#[cfg(CONFIG_POSIX_THREAD_CPUTIME)]
pub const CPUTIME_BASE: c_int = 0x1000;
#[cfg(CONFIG_POSIX_THREAD_CPUTIME)]
const CLOCK_THREAD_CPUTIME_ID: c_int = 3;

/// The CPU time of a thread's clock, in nanoseconds, as THREAD_RUNTIME_STATS counts it.
#[cfg(CONFIG_POSIX_THREAD_CPUTIME)]
fn cputime(clock: c_int) -> Option<i64> {
    let id = if clock == CLOCK_THREAD_CPUTIME_ID {
        hermes::thread::current()
    } else {
        let index = clock.checked_sub(CPUTIME_BASE)?;
        if !(0..hermes_config::MAX_THREADS as c_int).contains(&index) {
            return None;
        }
        hermes::ThreadId(index as u16)
    };
    let report = hermes::thread::runtime_stats(id)?;
    let hz = hermes::timing::frequency().max(1);
    Some((u128::from(report.total) * NANOS_PER_SEC as u128 / u128::from(hz)) as i64)
}

/// What a clock says now: one of `crate::time`'s, or a thread's CPU time.
fn read_clock(clock: c_int) -> Option<i64> {
    #[cfg(CONFIG_POSIX_THREAD_CPUTIME)]
    if let Some(nanos) = cputime(clock) {
        return Some(nanos);
    }
    time::now(clock)
}

/// # Safety
/// `out` is somewhere C can write a `struct timespec`.
#[unsafe(no_mangle)]
unsafe extern "C" fn clock_gettime(clock: c_int, out: *mut Timespec) -> c_int {
    let Some(now) = read_clock(clock) else {
        return errno::fail(code::EINVAL);
    };
    if out.is_null() {
        return errno::fail(code::EFAULT);
    }
    // SAFETY: as the caller says.
    unsafe { out.write(Timespec::from_nanos(now)) };
    0
}

/// Only CLOCK_REALTIME can be set: the monotonic clock is time since boot.
///
/// # Safety
/// `to` is a `struct timespec` C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn clock_settime(clock: c_int, to: *const Timespec) -> c_int {
    if clock != CLOCK_REALTIME {
        return errno::fail(code::EINVAL);
    }
    // SAFETY: as the caller says.
    match unsafe { super::deadline(to) } {
        Ok(nanos) if nanos >= 0 => {
            time::set_realtime(nanos);
            0
        }
        _ => errno::fail(code::EINVAL),
    }
}

/// The counter's period, at least a nanosecond.
///
/// # Safety
/// `out` is null or somewhere C can write a `struct timespec`.
#[unsafe(no_mangle)]
unsafe extern "C" fn clock_getres(clock: c_int, out: *mut Timespec) -> c_int {
    if read_clock(clock).is_none() {
        return errno::fail(code::EINVAL);
    }
    if !out.is_null() {
        let nanos = (NANOS_PER_SEC as u64)
            .div_ceil(hermes::time::cycles_per_sec().max(1))
            .max(1);
        // SAFETY: as the caller says.
        unsafe { out.write(Timespec::from_nanos(nanos as i64)) };
    }
    0
}

/// # Safety
/// `duration` is a `struct timespec` C can read; `remaining` is null or one it can write.
#[unsafe(no_mangle)]
unsafe extern "C" fn nanosleep(duration: *const Timespec, remaining: *mut Timespec) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { clock_nanosleep(CLOCK_MONOTONIC, 0, duration, remaining) } {
        0 => 0,
        error => errno::fail(error),
    }
}

/// Never interrupted, as there are no signals, so `remaining` is always 0 when it's asked for.
///
/// # Safety
/// As for `nanosleep`.
#[unsafe(no_mangle)]
unsafe extern "C" fn clock_nanosleep(
    clock: c_int,
    flags: c_int,
    time: *const Timespec,
    remaining: *mut Timespec,
) -> c_int {
    if time::now(clock).is_none() {
        return code::EINVAL;
    }
    // SAFETY: as the caller says.
    let nanos = match unsafe { super::deadline(time) } {
        Ok(nanos) => nanos,
        Err(error) => return error,
    };
    if flags & TIMER_ABSTIME != 0 {
        while !time::passed(clock, nanos) {
            let left = nanos - time::now(clock).unwrap_or(nanos);
            time::sleep_nanos(left);
        }
    } else {
        if nanos < 0 {
            return code::EINVAL;
        }
        time::sleep_nanos(nanos);
    }
    if !remaining.is_null() {
        // SAFETY: as the caller says.
        unsafe { remaining.write(Timespec { tv_sec: 0, tv_nsec: 0 }) };
    }
    0
}

#[repr(C)]
struct Timeval {
    tv_sec: i64,
    tv_usec: c_long,
}

/// # Safety
/// `out` is null or somewhere C can write a `struct timeval`.
#[unsafe(no_mangle)]
unsafe extern "C" fn gettimeofday(out: *mut Timeval, _zone: *mut core::ffi::c_void) -> c_int {
    if !out.is_null() {
        let now = Timespec::from_nanos(time::now(CLOCK_REALTIME).unwrap_or(0));
        // SAFETY: as the caller says.
        unsafe {
            out.write(Timeval {
                tv_sec: now.tv_sec,
                tv_usec: now.tv_nsec / 1000,
            })
        };
    }
    0
}
