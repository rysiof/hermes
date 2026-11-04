//! `POSIX_SEMAPHORES`: the kernel's semaphore in `sem_t`, and named ones in a table of
//! `CONFIG_POSIX_SEM_NAMED_MAX`.

use crate::errno::{self, code};
use crate::sync::{self, CSem, SEM_VALUE_MAX};
use crate::time::{self, CLOCK_REALTIME, Timespec};
use core::ffi::{CStr, c_char, c_int, c_void};
use hermes::lock::{KCell, KernelGuard};
use hermes::sync::Semaphore;
use hermes::time::Timeout;

/// # Safety
/// `sem` is a `sem_t` C has, which nothing's using.
#[unsafe(no_mangle)]
unsafe extern "C" fn sem_init(sem: *mut CSem, _pshared: c_int, value: u32) -> c_int {
    if value > SEM_VALUE_MAX {
        return errno::fail(code::EINVAL);
    }
    // SAFETY: as the caller says.
    match unsafe { sync::init(sem, Semaphore::new(value, SEM_VALUE_MAX)) } {
        Ok(_) => {
            // SAFETY: as above.
            unsafe { (*sem).named = 0 };
            0
        }
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// `sem` is a `sem_t` C has.
unsafe fn kernel(sem: *mut CSem) -> Result<&'static Semaphore, c_int> {
    // SAFETY: as the caller says.
    unsafe { sync::object(sem) }
}

/// # Safety
/// As for `kernel`.
#[unsafe(no_mangle)]
unsafe extern "C" fn sem_destroy(sem: *mut CSem) -> c_int {
    // SAFETY: as the caller says.
    if let Err(error) = unsafe { kernel(sem) } {
        return errno::fail(error);
    }
    // SAFETY: as above.
    if unsafe { (*sem).named } != 0 {
        return errno::fail(code::EINVAL);
    }
    // SAFETY: as above.
    unsafe { sync::destroy(sem) };
    0
}

/// # Safety
/// As for `kernel`.
#[unsafe(no_mangle)]
unsafe extern "C" fn sem_wait(sem: *mut CSem) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { kernel(sem) } {
        Ok(kernel) => {
            kernel.take(Timeout::Forever).expect("waiting forever can't fail");
            0
        }
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// As for `kernel`.
#[unsafe(no_mangle)]
unsafe extern "C" fn sem_trywait(sem: *mut CSem) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { kernel(sem) } {
        Ok(kernel) => match kernel.take(Timeout::NoWait) {
            Ok(()) => 0,
            Err(_) => errno::fail(code::EAGAIN),
        },
        Err(error) => errno::fail(error),
    }
}

/// `abstime` is only looked at if the semaphore can't be had at once, as POSIX allows.
///
/// # Safety
/// As for `kernel`, and `abstime` is a `struct timespec` C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn sem_timedwait(sem: *mut CSem, abstime: *const Timespec) -> c_int {
    // SAFETY: as the caller says.
    let kernel = match unsafe { kernel(sem) } {
        Ok(kernel) => kernel,
        Err(error) => return errno::fail(error),
    };
    if kernel.take(Timeout::NoWait).is_ok() {
        return 0;
    }
    // SAFETY: as the caller says.
    let deadline = match unsafe { super::deadline(abstime) } {
        Ok(deadline) => deadline,
        Err(error) => return errno::fail(error),
    };
    match time::wait_until(CLOCK_REALTIME, deadline, |timeout| {
        kernel.take(timeout).map_err(sync::wait_error)
    }) {
        Ok(()) => 0,
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// As for `kernel`.
#[unsafe(no_mangle)]
unsafe extern "C" fn sem_post(sem: *mut CSem) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { kernel(sem) } {
        Ok(kernel) => {
            if kernel.count() == SEM_VALUE_MAX {
                return errno::fail(code::EOVERFLOW);
            }
            kernel.give();
            0
        }
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// As for `kernel`, and `value` is somewhere C can write an int.
#[unsafe(no_mangle)]
unsafe extern "C" fn sem_getvalue(sem: *mut CSem, value: *mut c_int) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { kernel(sem) } {
        Ok(kernel) => {
            if value.is_null() {
                return errno::fail(code::EINVAL);
            }
            // SAFETY: as the caller says.
            unsafe { value.write(kernel.count() as c_int) };
            0
        }
        Err(error) => errno::fail(error),
    }
}

const NAMED: usize = hermes_config::POSIX_SEM_NAMED_MAX as usize;
const NAME_MAX: usize = 32;
const O_CREAT: c_int = 0o100;
const O_EXCL: c_int = 0o200;

struct Named {
    name: [u8; NAME_MAX],
    length: usize,
    /// How many opens haven't been closed.
    opens: u32,
    /// Unlinked, so it's gone once the last open is closed, and a new one can have its name.
    unlinked: bool,
    in_use: bool,
}

static NAMES: KCell<[Named; NAMED]> = KCell::new(
    [const {
        Named {
            name: [0; NAME_MAX],
            length: 0,
            opens: 0,
            unlinked: false,
            in_use: false,
        }
    }; NAMED],
);

struct Sems([core::cell::UnsafeCell<CSem>; NAMED]);
// SAFETY: each `sem_t` here is only used as C uses any `sem_t`, by the kernel object inside, which is Sync,
// and set up under the kernel lock.
unsafe impl Sync for Sems {}
static SEMS: Sems = Sems([const { core::cell::UnsafeCell::new(CSem::zeroed()) }; NAMED]);

/// A name POSIX allows: a slash, then no more of them.
///
/// # Safety
/// `name` is null or a C string.
unsafe fn name_of<'a>(name: *const c_char) -> Result<&'a [u8], c_int> {
    if name.is_null() {
        return Err(code::EINVAL);
    }
    // SAFETY: as the caller says.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    let rest = bytes.strip_prefix(b"/").ok_or(code::EINVAL)?;
    if rest.is_empty() || rest.contains(&b'/') {
        return Err(code::EINVAL);
    }
    if bytes.len() > NAME_MAX {
        return Err(code::ENAMETOOLONG);
    }
    Ok(bytes)
}

/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn __hermes_sem_open(name: *const c_char, flags: c_int, _mode: u32, value: u32) -> *mut c_void {
    let fail = |error| {
        errno::set(error);
        core::ptr::null_mut()
    };
    // SAFETY: as the caller says.
    let name = match unsafe { name_of(name) } {
        Ok(name) => name,
        Err(error) => return fail(error),
    };
    let mut guard = KernelGuard::lock();
    let names = NAMES.get(&mut guard.token);
    let found = names
        .iter()
        .position(|n| n.in_use && !n.unlinked && &n.name[..n.length] == name);
    let index = match found {
        Some(_) if flags & O_CREAT != 0 && flags & O_EXCL != 0 => return fail(code::EEXIST),
        Some(index) => index,
        None if flags & O_CREAT == 0 => return fail(code::ENOENT),
        None if value > SEM_VALUE_MAX => return fail(code::EINVAL),
        None => {
            let Some(index) = names.iter().position(|n| !n.in_use) else {
                return fail(code::ENFILE);
            };
            let entry = &mut names[index];
            entry.name[..name.len()].copy_from_slice(name);
            entry.length = name.len();
            entry.in_use = true;
            entry.unlinked = false;
            entry.opens = 0;
            let sem = SEMS.0[index].get();
            // SAFETY: a slot nobody has, so nothing uses its `sem_t`; the kernel lock is held, as `init`
            // would take it, so this does what it does by hand.
            unsafe {
                (*sem).k_write(Semaphore::new(value, SEM_VALUE_MAX));
                (*sem).state = sync::LIVE;
                (*sem).named = 1;
            }
            index
        }
    };
    names[index].opens += 1;
    SEMS.0[index].get().cast()
}

fn index_of(sem: *mut CSem) -> Option<usize> {
    SEMS.0.iter().position(|cell| cell.get() == sem)
}

/// Frees a slot nobody has open that's been unlinked.
fn tidy(entry: &mut Named, index: usize) {
    if entry.opens == 0 && entry.unlinked {
        entry.in_use = false;
        // SAFETY: nobody has it open, so nothing uses it.
        unsafe { (*SEMS.0[index].get()).state = sync::GONE };
    }
}

#[unsafe(no_mangle)]
extern "C" fn sem_close(sem: *mut CSem) -> c_int {
    let Some(index) = index_of(sem) else {
        return errno::fail(code::EINVAL);
    };
    let mut guard = KernelGuard::lock();
    let entry = &mut NAMES.get(&mut guard.token)[index];
    if !entry.in_use || entry.opens == 0 {
        return errno::fail(code::EINVAL);
    }
    entry.opens -= 1;
    tidy(entry, index);
    0
}

/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn sem_unlink(name: *const c_char) -> c_int {
    // SAFETY: as the caller says.
    let name = match unsafe { name_of(name) } {
        Ok(name) => name,
        Err(error) => return errno::fail(error),
    };
    let mut guard = KernelGuard::lock();
    let names = NAMES.get(&mut guard.token);
    let Some(index) = names
        .iter()
        .position(|n| n.in_use && !n.unlinked && &n.name[..n.length] == name)
    else {
        return errno::fail(code::ENOENT);
    };
    names[index].unlinked = true;
    tidy(&mut names[index], index);
    0
}
