//! `POSIX_THREADS`: threads, keys and `pthread_once`, on `crate::thread`'s table of the kernel's threads.

use crate::errno::code;
use crate::thread::{self, Entry, TABLE};
use core::ffi::{c_int, c_void};
use hermes::lock::{KCell, KernelGuard};

pub const KEYS: usize = hermes_config::POSIX_THREAD_KEYS_MAX as usize;
const DESTRUCTOR_ITERATIONS: usize = 4;
const ATTR_SET: c_int = 0x4154;
const PTHREAD_CREATE_DETACHED: c_int = 1;
const PTHREAD_EXPLICIT_SCHED: c_int = 1;

/// C's `pthread_attr_t`, which lib/c/libc/posix.c sets.
#[repr(C)]
pub struct Attr {
    initialized: c_int,
    detachstate: c_int,
    inheritsched: c_int,
    policy: c_int,
    priority: c_int,
    scope: c_int,
    stackaddr: *mut c_void,
    stacksize: usize,
    guardsize: usize,
}

#[repr(C)]
pub struct SchedParam {
    sched_priority: c_int,
}

/// # Safety
/// `out` is somewhere C can write a `pthread_t`, and `attr` is null or a `pthread_attr_t`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_create(
    out: *mut u32,
    attr: *const Attr,
    start: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    arg: *mut c_void,
) -> c_int {
    let Some(start) = start else {
        return code::EINVAL;
    };
    if out.is_null() {
        return code::EINVAL;
    }
    let mut stack = hermes_config::DYNAMIC_THREAD_STACK_SIZE as usize;
    let mut detached = false;
    let mut priority = hermes::thread::current_priority();
    let mut policy = thread::policy(thread::current_handle(), None).unwrap_or(SCHED_RR);
    if !attr.is_null() {
        // SAFETY: as the caller says.
        let attr = unsafe { &*attr };
        if attr.initialized != ATTR_SET {
            return code::EINVAL;
        }
        stack = attr.stacksize;
        detached = attr.detachstate == PTHREAD_CREATE_DETACHED;
        if attr.inheritsched == PTHREAD_EXPLICIT_SCHED {
            match thread::kernel_priority(attr.priority) {
                Some(explicit) => {
                    priority = explicit;
                    policy = attr.policy;
                }
                None => return code::EINVAL,
            }
        }
    }
    match thread::create(Entry::Posix(start), arg as usize, stack, priority, policy, detached) {
        Ok(handle) => {
            // SAFETY: as the caller says.
            unsafe { out.write(handle) };
            0
        }
        Err(error) => error,
    }
}

/// # Safety
/// `value` is null or somewhere C can write a pointer.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_join(handle: u32, value: *mut *mut c_void) -> c_int {
    match thread::join(handle, None) {
        Ok(result) => {
            if !value.is_null() {
                // SAFETY: as the caller says.
                unsafe { value.write(result as *mut c_void) };
            }
            0
        }
        Err(error) => error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn pthread_detach(handle: u32) -> c_int {
    match thread::detach(handle) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn pthread_self() -> u32 {
    thread::current_handle()
}

#[unsafe(no_mangle)]
extern "C" fn pthread_equal(a: u32, b: u32) -> c_int {
    c_int::from(a == b)
}

unsafe extern "C" {
    fn exit(status: c_int) -> !;
}

/// Ends the calling thread with `value` for its joiner. On a thread C didn't make, main's, it waits for
/// those C did, and then ends the image as success, as a process whose last thread is gone does.
#[unsafe(no_mangle)]
extern "C" fn pthread_exit(value: *mut c_void) -> ! {
    let handle = thread::current_handle();
    let index = (handle & 0xfff) as usize - 1;
    let created = {
        let mut guard = KernelGuard::lock();
        TABLE.get(&mut guard.token)[index].created
    };
    if !created {
        run_destructors(index);
        while thread::any_running() {
            hermes::thread::sleep(1);
        }
        // SAFETY: the C library's exit.
        unsafe { exit(0) }
    }
    thread::finish(index, value as usize);
    hermes::thread::exit(0)
}

/// `pthread_once`: 0 is not yet run, 1 is running, 2 is done.
#[repr(C)]
pub struct Once {
    state: c_int,
}

/// # Safety
/// `once` is a `pthread_once_t` C has.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_once(once: *mut Once, routine: Option<unsafe extern "C" fn()>) -> c_int {
    let Some(routine) = routine else {
        return code::EINVAL;
    };
    if once.is_null() {
        return code::EINVAL;
    }
    loop {
        let state = {
            let _guard = KernelGuard::lock();
            // SAFETY: as the caller says; the kernel lock makes the look and the claim one step.
            let once = unsafe { &mut *once };
            let state = once.state;
            if state == 0 {
                once.state = 1;
            }
            state
        };
        match state {
            0 => {
                // SAFETY: C's function, of the type pthread_once takes.
                unsafe { routine() };
                let _guard = KernelGuard::lock();
                // SAFETY: as above.
                unsafe { (*once).state = 2 };
                return 0;
            }
            1 => hermes::thread::sleep(1),
            _ => return 0,
        }
    }
}

const SCHED_OTHER: c_int = 0;
const SCHED_FIFO: c_int = 1;
const SCHED_RR: c_int = 2;

#[unsafe(no_mangle)]
extern "C" fn sched_get_priority_max(policy: c_int) -> c_int {
    match policy {
        SCHED_OTHER | SCHED_FIFO | SCHED_RR => hermes_config::NUM_PRIORITIES as c_int - 2,
        _ => crate::errno::fail(code::EINVAL),
    }
}

#[unsafe(no_mangle)]
extern "C" fn sched_get_priority_min(policy: c_int) -> c_int {
    match policy {
        SCHED_OTHER | SCHED_FIFO | SCHED_RR => 0,
        _ => crate::errno::fail(code::EINVAL),
    }
}

/// # Safety
/// `interval` is somewhere C can write a `struct timespec`.
#[unsafe(no_mangle)]
unsafe extern "C" fn sched_rr_get_interval(_pid: c_int, interval: *mut crate::time::Timespec) -> c_int {
    if interval.is_null() {
        return crate::errno::fail(code::EINVAL);
    }
    let ticks = if cfg!(CONFIG_SCHED_BITMAP) {
        hermes_config::TIMESLICE_TICKS as u64
    } else {
        0
    };
    let nanos = ticks * 1_000_000_000 / hermes_config::SYS_CLOCK_TICKS_PER_SEC as u64;
    // SAFETY: as the caller says.
    unsafe { interval.write(crate::time::Timespec::from_nanos(nanos as i64)) };
    0
}

/// # Safety
/// `policy` and `param` are somewhere C can write.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_getschedparam(handle: u32, policy: *mut c_int, param: *mut SchedParam) -> c_int {
    let Some(info) = thread::thread_of(handle).and_then(|id| hermes::thread::info(id.index())) else {
        return code::ESRCH;
    };
    if policy.is_null() || param.is_null() {
        return code::EINVAL;
    }
    // SAFETY: as the caller says.
    unsafe {
        policy.write(thread::policy(handle, None).unwrap_or(SCHED_RR));
        param.write(SchedParam {
            sched_priority: thread::posix_priority(info.priority),
        });
    }
    0
}

/// # Safety
/// `param` is a `struct sched_param` C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_setschedparam(handle: u32, policy: c_int, param: *const SchedParam) -> c_int {
    if param.is_null() || !matches!(policy, SCHED_OTHER | SCHED_FIFO | SCHED_RR) {
        return code::EINVAL;
    }
    // SAFETY: as the caller says.
    match pthread_setschedprio(handle, unsafe { (*param).sched_priority }) {
        0 => {
            thread::policy(handle, Some(policy));
            0
        }
        error => error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn pthread_setschedprio(handle: u32, priority: c_int) -> c_int {
    let Some(priority) = thread::kernel_priority(priority) else {
        return code::EINVAL;
    };
    match thread::thread_of(handle) {
        Some(id) => {
            hermes::thread::set_priority_of(id, priority);
            0
        }
        None => code::ESRCH,
    }
}

/// Keys: a destructor each, and a value per thread in its record. A key's number is its index and
/// one, so that a zeroed `pthread_key_t` is none.
#[derive(Clone, Copy)]
struct Key {
    in_use: bool,
    destructor: Option<unsafe extern "C" fn(*mut c_void)>,
}

static KEY_TABLE: KCell<[Key; KEYS]> = KCell::new(
    [Key {
        in_use: false,
        destructor: None,
    }; KEYS],
);

fn key_index(key: u32) -> Option<usize> {
    let index = (key as usize).checked_sub(1)?;
    let mut guard = KernelGuard::lock();
    KEY_TABLE
        .get(&mut guard.token)
        .get(index)
        .filter(|k| k.in_use)
        .map(|_| index)
}

/// # Safety
/// `out` is somewhere C can write a `pthread_key_t`.
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_key_create(out: *mut u32, destructor: Option<unsafe extern "C" fn(*mut c_void)>) -> c_int {
    if out.is_null() {
        return code::EINVAL;
    }
    let index = {
        let mut guard = KernelGuard::lock();
        let keys = KEY_TABLE.get(&mut guard.token);
        let Some(index) = keys.iter().position(|key| !key.in_use) else {
            return code::EAGAIN;
        };
        keys[index] = Key {
            in_use: true,
            destructor,
        };
        // Every thread's value starts as null, for a key that's new.
        for record in TABLE.get(&mut guard.token).iter_mut() {
            record.keys[index] = 0;
        }
        index
    };
    // SAFETY: as the caller says.
    unsafe { out.write(index as u32 + 1) };
    0
}

#[unsafe(no_mangle)]
extern "C" fn pthread_key_delete(key: u32) -> c_int {
    let Some(index) = key_index(key) else {
        return code::EINVAL;
    };
    let mut guard = KernelGuard::lock();
    KEY_TABLE.get(&mut guard.token)[index].in_use = false;
    0
}

#[unsafe(no_mangle)]
extern "C" fn pthread_getspecific(key: u32) -> *mut c_void {
    let Some(index) = key_index(key) else {
        return core::ptr::null_mut();
    };
    let me = hermes::thread::current().index();
    let mut guard = KernelGuard::lock();
    TABLE.get(&mut guard.token)[me].keys[index] as *mut c_void
}

#[unsafe(no_mangle)]
extern "C" fn pthread_setspecific(key: u32, value: *const c_void) -> c_int {
    let Some(index) = key_index(key) else {
        return code::EINVAL;
    };
    // A thread that's never been asked about has no record yet, and needs one before it has values.
    thread::current_handle();
    let me = hermes::thread::current().index();
    let mut guard = KernelGuard::lock();
    TABLE.get(&mut guard.token)[me].keys[index] = value as usize;
    0
}

/// Runs the destructors of a thread's values that aren't null, as it ends, setting each to null first,
/// and again for any a destructor set, up to PTHREAD_DESTRUCTOR_ITERATIONS times.
pub fn run_destructors(index: usize) {
    for _ in 0..DESTRUCTOR_ITERATIONS {
        let mut ran = false;
        for key in 0..KEYS {
            let (value, destructor) = {
                let mut guard = KernelGuard::lock();
                let entry = KEY_TABLE.get(&mut guard.token)[key];
                let value = core::mem::take(&mut TABLE.get(&mut guard.token)[index].keys[key]);
                (value, entry.destructor.filter(|_| entry.in_use))
            };
            if let (Some(destructor), true) = (destructor, value != 0) {
                ran = true;
                // SAFETY: C's destructor for this key, with the value this thread gave it.
                unsafe { destructor(value as *mut c_void) };
            }
        }
        if !ran {
            return;
        }
    }
}

/// The clock of a thread's CPU time, for `clock_gettime`: `POSIX_THREAD_CPUTIME`.
///
/// # Safety
/// `clock` is somewhere C can write a `clockid_t`.
#[cfg(CONFIG_POSIX_THREAD_CPUTIME)]
#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_getcpuclockid(handle: u32, clock: *mut c_int) -> c_int {
    let index = {
        let mut guard = KernelGuard::lock();
        crate::thread::index_of(handle, crate::thread::TABLE.get(&mut guard.token))
    };
    let Some(index) = index else {
        return code::ESRCH;
    };
    if clock.is_null() {
        return code::EINVAL;
    }
    // SAFETY: as the caller says.
    unsafe { clock.write(super::clock::CPUTIME_BASE + index as c_int) };
    0
}
