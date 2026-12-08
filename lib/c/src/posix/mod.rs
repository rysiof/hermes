//! The POSIX subset, each part behind Zephyr's option for it.

#[cfg(CONFIG_POSIX_API)]
mod api;
#[cfg(CONFIG_POSIX_CLOCK)]
mod clock;
#[cfg(CONFIG_ZVFS_EVENTFD)]
pub mod eventfd;
#[cfg(all(CONFIG_POSIX_FILE_SYSTEM, CONFIG_FILE_SYSTEM))]
pub mod fs;
#[cfg(CONFIG_POSIX_MESSAGE_PASSING)]
mod mqueue;
#[cfg(CONFIG_POSIX_THREADS)]
mod mutex;
#[cfg(all(CONFIG_NET_SOCKETS_POSIX_NAMES, CONFIG_NET_SOCKETS))]
mod netdb;
#[cfg(all(CONFIG_ZVFS_POLL, CONFIG_NET_SOCKETS_POSIX_NAMES, CONFIG_NET_SOCKETS))]
pub mod poll;
#[cfg(CONFIG_POSIX_THREADS)]
pub mod pthread;
#[cfg(CONFIG_POSIX_SEMAPHORES)]
mod semaphore;
#[cfg(all(CONFIG_NET_SOCKETS_POSIX_NAMES, CONFIG_NET_SOCKETS))]
pub mod socket;
#[cfg(CONFIG_POSIX_TIMERS)]
mod timer;

use crate::time::Timespec;
use core::ffi::c_int;

/// An absolute time from C, in nanoseconds, or EINVAL for a null or one with too many nanoseconds.
///
/// # Safety
/// `time` is null or a `struct timespec` C can read.
pub unsafe fn deadline(time: *const Timespec) -> Result<i64, c_int> {
    if time.is_null() {
        return Err(crate::errno::code::EINVAL);
    }
    // SAFETY: as the caller says.
    unsafe { time.read() }.nanos().ok_or(crate::errno::code::EINVAL)
}
