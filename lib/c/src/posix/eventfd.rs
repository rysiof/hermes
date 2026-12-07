//! `ZVFS_EVENTFD`: `eventfd`, a 64-bit counter on a file descriptor. A write adds to it, and a read takes it
//! all, or with `EFD_SEMAPHORE` one, as eight bytes, waiting while it's zero unless the descriptor is
//! nonblocking. A write that would take it past `u64::MAX - 1` waits, or is EAGAIN, as Linux's does.
//!
//! The count is under the descriptor's own mutex, and a change wakes whoever's waiting by a semaphore of the
//! descriptor's, which they then look again for themselves.

use crate::errno::{self, code};
use crate::fd::{self, Kind, O_NONBLOCK};
use core::ffi::{c_int, c_uint};
use hermes::sync::Semaphore;
use hermes::time::Timeout;

const EFD_SEMAPHORE: c_int = 1;
const EFD_NONBLOCK: c_int = O_NONBLOCK;
const EFD_CLOEXEC: c_int = 0o2_000_000;
const MAX: u64 = u64::MAX - 1;

pub struct EventFd {
    count: u64,
    semaphore: bool,
    /// Given at every change, for anyone waiting on one.
    changed: Semaphore,
}

impl EventFd {
    /// Takes what a read takes, if there's any.
    fn take(&mut self) -> Option<u64> {
        if self.count == 0 {
            return None;
        }
        let taken = if self.semaphore { 1 } else { self.count };
        self.count -= taken;
        Some(taken)
    }

    /// Adds `value`, if it fits.
    fn add(&mut self, value: u64) -> bool {
        match self.count.checked_add(value) {
            Some(sum) if sum <= MAX => {
                self.count = sum;
                true
            }
            _ => false,
        }
    }
}

/// The descriptor's semaphore as the kernel's objects are, `'static`.
///
/// # Safety
/// `changed` is in a descriptor's object, which is leaked onto the heap and only freed once no call is using
/// it, and the caller is one using it until it's done with this.
unsafe fn forever(changed: *const Semaphore) -> &'static Semaphore {
    // SAFETY: as the caller says.
    unsafe { &*changed }
}

fn wake(changed: &Semaphore) {
    // SAFETY: the caller has the descriptor in use, holding its lock.
    unsafe { forever(changed) }.give();
}

/// A read of eight bytes: what it takes, waiting for there to be some unless it's nonblocking.
// The descriptor can be something else only with files or sockets in the image.
#[allow(irrefutable_let_patterns)]
pub fn read_event(open: &fd::Using, out: &mut [u8]) -> Result<usize, c_int> {
    if out.len() < 8 {
        return Err(code::EINVAL);
    }
    loop {
        let changed = {
            let mut kind = open.lock();
            let Kind::Event(event) = &mut *kind else {
                return Err(code::EBADF);
            };
            if let Some(taken) = event.take() {
                out[..8].copy_from_slice(&taken.to_ne_bytes());
                wake(&event.changed);
                return Ok(8);
            }
            core::ptr::from_ref(&event.changed)
        };
        if open.nonblocking() {
            return Err(code::EAGAIN);
        }
        // SAFETY: the descriptor's object is on the heap, and `open` keeps it there while it's in use.
        let _ = unsafe { forever(changed) }.take(Timeout::Forever);
    }
}

/// A write of eight bytes: adds them, waiting for room unless it's nonblocking.
#[allow(irrefutable_let_patterns)]
pub fn write_event(open: &fd::Using, data: &[u8]) -> Result<usize, c_int> {
    let Some(bytes) = data.get(..8) else {
        return Err(code::EINVAL);
    };
    let value = u64::from_ne_bytes(bytes.try_into().expect("eight bytes"));
    if value == u64::MAX {
        return Err(code::EINVAL);
    }
    loop {
        let changed = {
            let mut kind = open.lock();
            let Kind::Event(event) = &mut *kind else {
                return Err(code::EBADF);
            };
            if event.add(value) {
                wake(&event.changed);
                return Ok(8);
            }
            core::ptr::from_ref(&event.changed)
        };
        if open.nonblocking() {
            return Err(code::EAGAIN);
        }
        // SAFETY: as in `read`.
        let _ = unsafe { forever(changed) }.take(Timeout::Forever);
    }
}

#[unsafe(no_mangle)]
extern "C" fn eventfd(initial: c_uint, flags: c_int) -> c_int {
    if flags & !(EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC) != 0 {
        return errno::fail(code::EINVAL);
    }
    let event = EventFd {
        count: u64::from(initial),
        semaphore: flags & EFD_SEMAPHORE != 0,
        changed: Semaphore::new(0, 1),
    };
    match fd::install(Kind::Event(event), flags & EFD_NONBLOCK) {
        Ok(fd) => fd,
        Err(error) => errno::fail(error),
    }
}

unsafe extern "C" {
    fn read(fd: c_int, out: *mut core::ffi::c_void, count: usize) -> isize;
    fn write(fd: c_int, data: *const core::ffi::c_void, count: usize) -> isize;
}

/// # Safety
/// `value` is somewhere C can write a `uint64_t`.
#[unsafe(no_mangle)]
unsafe extern "C" fn eventfd_read(fd: c_int, value: *mut u64) -> c_int {
    // SAFETY: eight bytes there, as the caller says.
    if unsafe { read(fd, value.cast(), 8) } == 8 {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
extern "C" fn eventfd_write(fd: c_int, value: u64) -> c_int {
    // SAFETY: eight bytes on this stack.
    if unsafe { write(fd, (&raw const value).cast(), 8) } == 8 {
        0
    } else {
        -1
    }
}
