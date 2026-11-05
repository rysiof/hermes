//! `errno`, one per thread: a word per slot of the kernel's thread table, found by the current thread's
//! slot. A thread that's new to a slot starts with it at 0, as `thread` sees to for the threads it makes.

use core::cell::UnsafeCell;
use core::ffi::c_int;

/// The C library's own errno numbers, which are Linux's, as `lib/c/include/errno.h` has them.
#[allow(dead_code)]
pub mod code {
    use core::ffi::c_int;
    pub const EPERM: c_int = 1;
    pub const ENOENT: c_int = 2;
    pub const ESRCH: c_int = 3;
    pub const EINTR: c_int = 4;
    pub const EIO: c_int = 5;
    pub const ENXIO: c_int = 6;
    pub const EBADF: c_int = 9;
    pub const EAGAIN: c_int = 11;
    pub const ENOMEM: c_int = 12;
    pub const EACCES: c_int = 13;
    pub const EFAULT: c_int = 14;
    pub const EBUSY: c_int = 16;
    pub const EEXIST: c_int = 17;
    pub const ENODEV: c_int = 19;
    pub const ENOTDIR: c_int = 20;
    pub const EISDIR: c_int = 21;
    pub const EINVAL: c_int = 22;
    pub const ENFILE: c_int = 23;
    pub const EMFILE: c_int = 24;
    pub const ENOTTY: c_int = 25;
    pub const EFBIG: c_int = 27;
    pub const ENOSPC: c_int = 28;
    pub const ESPIPE: c_int = 29;
    pub const EROFS: c_int = 30;
    pub const EPIPE: c_int = 32;
    pub const EDOM: c_int = 33;
    pub const ERANGE: c_int = 34;
    pub const EDEADLK: c_int = 35;
    pub const ENAMETOOLONG: c_int = 36;
    pub const ENOSYS: c_int = 38;
    pub const ENOTEMPTY: c_int = 39;
    pub const ENOMSG: c_int = 42;
    pub const EOVERFLOW: c_int = 75;
    pub const ENOTSOCK: c_int = 88;
    pub const EDESTADDRREQ: c_int = 89;
    pub const EMSGSIZE: c_int = 90;
    pub const ENOPROTOOPT: c_int = 92;
    pub const EPROTONOSUPPORT: c_int = 93;
    pub const EOPNOTSUPP: c_int = 95;
    pub const ENOTSUP: c_int = EOPNOTSUPP;
    pub const EAFNOSUPPORT: c_int = 97;
    pub const EADDRINUSE: c_int = 98;
    pub const EADDRNOTAVAIL: c_int = 99;
    pub const ENETDOWN: c_int = 100;
    pub const ENETUNREACH: c_int = 101;
    pub const ECONNABORTED: c_int = 103;
    pub const ECONNRESET: c_int = 104;
    pub const ENOBUFS: c_int = 105;
    pub const EISCONN: c_int = 106;
    pub const ENOTCONN: c_int = 107;
    pub const ETIMEDOUT: c_int = 110;
    pub const ECONNREFUSED: c_int = 111;
    pub const EHOSTUNREACH: c_int = 113;
    pub const EALREADY: c_int = 114;
    pub const EINPROGRESS: c_int = 115;
}

struct Slots([UnsafeCell<c_int>; SLOTS]);

// SAFETY: each word is only ever reached through the pointer `__errno_location` gives the thread in its
// slot, and C's own rules make errno that thread's alone.
unsafe impl Sync for Slots {}

#[cfg(CONFIG_MULTITHREADING)]
const SLOTS: usize = hermes_config::MAX_THREADS as usize;
#[cfg(not(CONFIG_MULTITHREADING))]
const SLOTS: usize = 1;

static ERRNO: Slots = Slots([const { UnsafeCell::new(0) }; SLOTS]);

#[cfg(CONFIG_MULTITHREADING)]
fn slot() -> usize {
    hermes::thread::current().index()
}

#[cfg(not(CONFIG_MULTITHREADING))]
fn slot() -> usize {
    0
}

/// The calling thread's errno, as C's `errno` macro reads and writes it.
#[unsafe(no_mangle)]
extern "C" fn __errno_location() -> *mut c_int {
    ERRNO.0[slot()].get()
}

/// Sets the calling thread's errno.
pub fn set(value: c_int) {
    // SAFETY: the calling thread's own word, which only it uses.
    unsafe { *__errno_location() = value };
}

/// Starts slot `index`'s errno over, for a thread that's about to start there.
#[cfg_attr(not(CONFIG_DYNAMIC_THREAD), allow(dead_code))]
pub fn reset(index: usize) {
    // SAFETY: nothing runs in that slot yet, so nothing else uses its word.
    unsafe { *ERRNO.0[index].get() = 0 };
}

/// -1 with errno set, as most POSIX calls fail.
pub fn fail<T: From<i8>>(error: c_int) -> T {
    set(error);
    T::from(-1)
}
