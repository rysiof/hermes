//! `POSIX_THREADS`' mutexes and condition variables, on the kernel's, kept inside the C objects.
//!
//! The kernel's mutex is recursive, with priority inheritance, and says when it's unlocked by a thread
//! that hasn't it. POSIX's types are that and checks before it: a NORMAL mutex locked again by its owner
//! deadlocks, as POSIX says it does, rather than counting; ERRORCHECK says EDEADLK; RECURSIVE counts.

use crate::errno::code;
use crate::sync::{self, CCondVar, CMutex, mutex_error};
use crate::time::{self, CLOCK_REALTIME, Timespec};
use core::ffi::c_int;
use hermes::sync::{CondVar, Mutex, MutexError, WaitError};
use hermes::time::Timeout;

const NORMAL: c_int = 0;
const RECURSIVE: c_int = 1;
const ERRORCHECK: c_int = 2;
const ATTR_SET: c_int = 0x4154;

#[repr(C)]
pub struct MutexAttr {
    initialized: c_int,
    kind: c_int,
    protocol: c_int,
    pshared: c_int,
}

#[repr(C)]
pub struct CondAttr {
    initialized: c_int,
    clock: c_int,
    pshared: c_int,
}

/// # Safety
/// `mutex` is a `pthread_mutex_t` C has, and `attr` is null or a `pthread_mutexattr_t`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_mutex_init(mutex: *mut CMutex, attr: *const MutexAttr) -> c_int {
    let kind = if attr.is_null() {
        NORMAL
    } else {
        // SAFETY: as the caller says.
        let attr = unsafe { &*attr };
        if attr.initialized != ATTR_SET {
            return code::EINVAL;
        }
        attr.kind
    };
    // SAFETY: as the caller says.
    match unsafe { sync::init(mutex, Mutex::new()) } {
        Ok(_) => {
            // SAFETY: as the caller says, and set up just now.
            unsafe { (*mutex).kind = kind };
            0
        }
        Err(error) => error,
    }
}

/// # Safety
/// As for `pthread_mutex_init`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_mutex_destroy(mutex: *mut CMutex) -> c_int {
    // SAFETY: as the caller says.
    let kernel = match unsafe { sync::object(mutex) } {
        Ok(kernel) => kernel,
        Err(error) => return error,
    };
    if kernel.holder().is_some() {
        return code::EBUSY;
    }
    // SAFETY: as the caller says.
    unsafe { sync::destroy(mutex) };
    0
}

/// How long a lock may wait: not at all, until a deadline on CLOCK_REALTIME, or for good.
#[derive(Clone, Copy)]
enum Wait {
    No,
    Until(i64),
    Forever,
}

/// # Safety
/// As for `pthread_mutex_init`.
unsafe fn lock(mutex: *mut CMutex, wait: Wait) -> c_int {
    // SAFETY: as the caller says.
    let kernel = match unsafe { sync::object(mutex) } {
        Ok(kernel) => kernel,
        Err(error) => return error,
    };
    // SAFETY: as the caller says, and it's set up.
    let kind = unsafe { (*mutex).kind };
    let me = hermes::thread::current();
    if kernel.holder() == Some(me) {
        match kind {
            RECURSIVE => {}
            ERRORCHECK => return code::EDEADLK,
            // NORMAL: a thread waiting for itself, which never ends, but for a timeout.
            _ => {
                return match wait {
                    Wait::No => code::EBUSY,
                    Wait::Until(deadline) => {
                        while !time::passed(CLOCK_REALTIME, deadline) {
                            hermes::thread::sleep_us(1000);
                        }
                        code::ETIMEDOUT
                    }
                    Wait::Forever => loop {
                        hermes::thread::sleep(u64::from(u32::MAX));
                    },
                };
            }
        }
    }
    let result = match wait {
        Wait::No => kernel.lock(Timeout::NoWait).map_err(mutex_error),
        Wait::Forever => kernel.lock(Timeout::Forever).map_err(mutex_error),
        Wait::Until(deadline) => time::wait_until(CLOCK_REALTIME, deadline, |timeout| {
            kernel.lock(timeout).map_err(mutex_error)
        }),
    };
    match result {
        Ok(()) => 0,
        Err(error) => error,
    }
}

/// # Safety
/// As for `pthread_mutex_init`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_mutex_lock(mutex: *mut CMutex) -> c_int {
    // SAFETY: as the caller says.
    unsafe { lock(mutex, Wait::Forever) }
}

/// # Safety
/// As for `pthread_mutex_init`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_mutex_trylock(mutex: *mut CMutex) -> c_int {
    // SAFETY: as the caller says.
    unsafe { lock(mutex, Wait::No) }
}

/// # Safety
/// As for `pthread_mutex_init`, and `abstime` is a `struct timespec` C can read. It's only looked at if
/// the mutex can't be had at once, as POSIX allows.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_mutex_timedlock(mutex: *mut CMutex, abstime: *const Timespec) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { lock(mutex, Wait::No) } {
        code::EBUSY => {}
        result => return result,
    }
    // SAFETY: as the caller says.
    match unsafe { super::deadline(abstime) } {
        // SAFETY: as the caller says.
        Ok(deadline) => unsafe { lock(mutex, Wait::Until(deadline)) },
        Err(error) => error,
    }
}

/// # Safety
/// As for `pthread_mutex_init`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_mutex_unlock(mutex: *mut CMutex) -> c_int {
    // SAFETY: as the caller says.
    let kernel = match unsafe { sync::object(mutex) } {
        Ok(kernel) => kernel,
        Err(error) => return error,
    };
    match kernel.unlock() {
        Ok(()) => 0,
        Err(error) => mutex_error(error),
    }
}

/// # Safety
/// `cond` is a `pthread_cond_t` C has, and `attr` is null or a `pthread_condattr_t`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_cond_init(cond: *mut CCondVar, attr: *const CondAttr) -> c_int {
    let clock = if attr.is_null() {
        CLOCK_REALTIME
    } else {
        // SAFETY: as the caller says.
        let attr = unsafe { &*attr };
        if attr.initialized != ATTR_SET {
            return code::EINVAL;
        }
        attr.clock
    };
    // SAFETY: as the caller says.
    match unsafe { sync::init(cond, CondVar::new()) } {
        Ok(_) => {
            // SAFETY: as the caller says, and set up just now.
            unsafe { (*cond).clock = clock };
            0
        }
        Err(error) => error,
    }
}

/// # Safety
/// As for `pthread_cond_init`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_cond_destroy(cond: *mut CCondVar) -> c_int {
    // SAFETY: as the caller says.
    if let Err(error) = unsafe { sync::object(cond) } {
        return error;
    }
    // SAFETY: as the caller says.
    unsafe { sync::destroy(cond) };
    0
}

/// # Safety
/// `cond` and `mutex` are C's, and the caller holds the mutex.
unsafe fn wait(cond: *mut CCondVar, mutex: *mut CMutex, deadline: Option<i64>) -> c_int {
    // SAFETY: as the caller says.
    let (condvar, kernel) = match unsafe { (sync::object(cond), sync::object(mutex)) } {
        (Ok(condvar), Ok(kernel)) => (condvar, kernel),
        (Err(error), _) | (_, Err(error)) => return error,
    };
    if kernel.holder() != Some(hermes::thread::current()) {
        return code::EPERM;
    }
    let result = match deadline {
        None => condvar.wait(kernel, Timeout::Forever),
        Some(deadline) => {
            // SAFETY: as the caller says, and it's set up.
            let clock = unsafe { (*cond).clock };
            // A kernel timeout ends at a tick, which can be just before a deadline between ticks: it's
            // only ETIMEDOUT once the deadline's passed on the condition variable's own clock.
            loop {
                let timeout = time::until(clock, deadline);
                if timeout == Timeout::NoWait {
                    break Err(MutexError::Wait(WaitError::TimedOut));
                }
                match condvar.wait(kernel, timeout) {
                    Err(MutexError::Wait(WaitError::TimedOut)) if !time::passed(clock, deadline) => continue,
                    result => break result,
                }
            }
        }
    };
    match result {
        Ok(()) => 0,
        Err(MutexError::Wait(_)) => code::ETIMEDOUT,
        Err(error) => mutex_error(error),
    }
}

/// # Safety
/// As for `wait`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_cond_wait(cond: *mut CCondVar, mutex: *mut CMutex) -> c_int {
    // SAFETY: as the caller says.
    unsafe { wait(cond, mutex, None) }
}

/// # Safety
/// As for `wait`, and `abstime` is a `struct timespec` C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_cond_timedwait(
    cond: *mut CCondVar,
    mutex: *mut CMutex,
    abstime: *const Timespec,
) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { super::deadline(abstime) } {
        // SAFETY: as the caller says.
        Ok(deadline) => unsafe { wait(cond, mutex, Some(deadline)) },
        Err(error) => error,
    }
}

/// # Safety
/// As for `pthread_cond_init`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_cond_signal(cond: *mut CCondVar) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { sync::object(cond) } {
        Ok(condvar) => {
            condvar.notify_one();
            0
        }
        Err(error) => error,
    }
}

/// # Safety
/// As for `pthread_cond_init`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_cond_broadcast(cond: *mut CCondVar) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { sync::object(cond) } {
        Ok(condvar) => {
            condvar.notify_all();
            0
        }
        Err(error) => error,
    }
}
