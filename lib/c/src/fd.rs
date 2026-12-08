//! File descriptors: 0, 1 and 2 are the console, and the rest, up to `CONFIG_POSIX_OPEN_MAX`, are files
//! (`CONFIG_POSIX_FILE_SYSTEM`) and sockets (`CONFIG_NET_SOCKETS_POSIX_NAMES`), one table for both, as POSIX
//! has it.
//!
//! An open descriptor is an object on the heap that the table points at, with a count of the calls using
//! it. A call takes it from the table, which only takes the kernel lock for a moment, and then the
//! object's own mutex for what it does, so that a file being read doesn't hold up one being written. A
//! close takes it out of the table, and the last call using it frees it.

use crate::errno::{self, code};
use alloc::boxed::Box;
use core::ffi::{c_int, c_long, c_void};
use hermes::lock::{KCell, KernelGuard};
use hermes::sync::{Locked, LockedGuard};
use hermes::time::Timeout;

const OPEN_MAX: usize = hermes_config::POSIX_OPEN_MAX as usize;
const FIRST: usize = 3;

pub const O_ACCMODE: c_int = 0o3;
pub const O_WRONLY: c_int = 0o1;
pub const O_RDWR: c_int = 0o2;
pub const O_CREAT: c_int = 0o100;
pub const O_EXCL: c_int = 0o200;
pub const O_TRUNC: c_int = 0o1000;
pub const O_APPEND: c_int = 0o2000;
pub const O_NONBLOCK: c_int = 0o4000;

/// What an open descriptor is.
pub enum Kind {
    #[cfg(all(CONFIG_POSIX_FILE_SYSTEM, CONFIG_FILE_SYSTEM))]
    File(crate::posix::fs::OpenFile),
    #[cfg(all(CONFIG_NET_SOCKETS_POSIX_NAMES, CONFIG_NET_SOCKETS))]
    Socket(crate::posix::socket::Socket),
    #[cfg(CONFIG_ZVFS_EVENTFD)]
    Event(crate::posix::eventfd::EventFd),
}

pub struct Open {
    pub kind: Locked<Kind>,
    /// O_NONBLOCK and O_APPEND, and how it may be used, as open and fcntl set them.
    pub flags: KCell<c_int>,
    users: KCell<u32>,
    closed: KCell<bool>,
}

static TABLE: KCell<[Option<&'static Open>; OPEN_MAX]> = KCell::new([None; OPEN_MAX]);

/// A descriptor some call is using, which can't be freed until it's done.
pub struct Using(&'static Open);

impl Using {
    pub fn lock(&self) -> LockedGuard<Kind> {
        self.0.kind.lock(Timeout::Forever).expect("waiting forever can't fail")
    }

    pub fn flags(&self) -> c_int {
        let mut guard = KernelGuard::lock();
        *self.0.flags.get(&mut guard.token)
    }

    pub fn set_flags(&self, flags: c_int) {
        let mut guard = KernelGuard::lock();
        *self.0.flags.get(&mut guard.token) = flags;
    }

    pub fn nonblocking(&self) -> bool {
        self.flags() & O_NONBLOCK != 0
    }
}

impl Drop for Using {
    fn drop(&mut self) {
        let free = {
            let mut guard = KernelGuard::lock();
            let users = self.0.users.get(&mut guard.token);
            *users -= 1;
            *users == 0 && *self.0.closed.get(&mut guard.token)
        };
        if free {
            // SAFETY: it came from `Box::leak` in `install`, it's out of the table, and this was the last
            // call using it.
            drop(unsafe { Box::from_raw(core::ptr::from_ref(self.0).cast_mut()) });
        }
    }
}

/// Puts `kind` in the lowest free descriptor, as POSIX says open and socket choose.
pub fn install(kind: Kind, flags: c_int) -> Result<c_int, c_int> {
    let open: &'static Open = Box::leak(Box::new(Open {
        kind: Locked::new(kind),
        flags: KCell::new(flags),
        users: KCell::new(0),
        closed: KCell::new(false),
    }));
    let index = {
        let mut guard = KernelGuard::lock();
        let table = TABLE.get(&mut guard.token);
        let index = (FIRST..OPEN_MAX).find(|&index| table[index].is_none());
        if let Some(index) = index {
            table[index] = Some(open);
        }
        index
    };
    match index {
        Some(index) => Ok(index as c_int),
        None => {
            // SAFETY: from `Box::leak` just now, and nowhere else.
            drop(unsafe { Box::from_raw(core::ptr::from_ref(open).cast_mut()) });
            Err(code::EMFILE)
        }
    }
}

/// The descriptor `fd`, for a call to use, or EBADF.
pub fn get(fd: c_int) -> Result<Using, c_int> {
    let mut guard = KernelGuard::lock();
    let open = usize::try_from(fd)
        .ok()
        .and_then(|index| TABLE.get(&mut guard.token).get(index).copied().flatten())
        .ok_or(code::EBADF)?;
    *open.users.get(&mut guard.token) += 1;
    Ok(Using(open))
}

/// Takes `fd` out of the table, to be freed, and with it what it is, once nothing's using it.
pub fn release(fd: c_int) -> Result<(), c_int> {
    let open = {
        let mut guard = KernelGuard::lock();
        let slot = usize::try_from(fd)
            .ok()
            .and_then(|index| TABLE.get(&mut guard.token).get_mut(index))
            .ok_or(code::EBADF)?;
        let open = slot.take().ok_or(code::EBADF)?;
        *open.closed.get(&mut guard.token) = true;
        *open.users.get(&mut guard.token) += 1;
        Using(open)
    };
    #[cfg(all(CONFIG_POSIX_FILE_SYSTEM, CONFIG_FILE_SYSTEM))]
    #[allow(irrefutable_let_patterns)]
    if let Kind::File(file) = &mut *open.lock() {
        file.close()?;
    }
    drop(open);
    Ok(())
}

#[cfg(CONFIG_CONSOLE_INPUT)]
fn console_read(out: &mut [u8]) -> isize {
    // Blocks for the first byte, as a terminal does, and then takes what's already there.
    let mut n = 0;
    while n < out.len() {
        let timeout = if n == 0 { Timeout::Forever } else { Timeout::NoWait };
        match hermes::console::input::read(timeout) {
            Ok(byte) => {
                out[n] = byte;
                n += 1;
                if byte == b'\n' {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    n as isize
}

#[cfg(not(CONFIG_CONSOLE_INPUT))]
fn console_read(_out: &mut [u8]) -> isize {
    // Nothing can be typed at a console nobody reads, so it's at its end.
    0
}

/// # Safety
/// `buffer` is `count` bytes C can write.
#[unsafe(no_mangle)]
unsafe extern "C" fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize {
    if count == 0 {
        return 0;
    }
    if buffer.is_null() {
        return errno::fail(code::EFAULT);
    }
    // SAFETY: as the caller says.
    let out = unsafe { core::slice::from_raw_parts_mut(buffer.cast::<u8>(), count) };
    match fd {
        0 => console_read(out),
        1 | 2 => errno::fail(code::EBADF),
        _ => match get(fd) {
            Ok(open) => match read_open(&open, out) {
                Ok(n) => n as isize,
                Err(error) => errno::fail(error),
            },
            Err(error) => errno::fail(error),
        },
    }
}

#[allow(unused_variables)]
fn read_open(open: &Using, out: &mut [u8]) -> Result<usize, c_int> {
    #[cfg(CONFIG_ZVFS_EVENTFD)]
    if matches!(&*open.lock(), Kind::Event(_)) {
        return crate::posix::eventfd::read_event(open, out);
    }
    #[cfg(all(CONFIG_NET_SOCKETS_POSIX_NAMES, CONFIG_NET_SOCKETS))]
    if crate::posix::socket::is_socket(open) {
        return crate::posix::socket::receive(open, out, 0, None);
    }
    match &mut *open.lock() {
        #[cfg(all(CONFIG_POSIX_FILE_SYSTEM, CONFIG_FILE_SYSTEM))]
        Kind::File(file) => file.read(out),
        #[allow(unreachable_patterns)]
        _ => Err(code::EBADF),
    }
}

/// # Safety
/// `data` is `count` bytes C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn write(fd: c_int, data: *const c_void, count: usize) -> isize {
    if count == 0 {
        return 0;
    }
    if data.is_null() {
        return errno::fail(code::EFAULT);
    }
    // SAFETY: as the caller says.
    let data = unsafe { core::slice::from_raw_parts(data.cast::<u8>(), count) };
    match fd {
        1 | 2 => {
            crate::console::write(data);
            count as isize
        }
        0 => errno::fail(code::EBADF),
        _ => match get(fd) {
            Ok(open) => match write_open(&open, data) {
                Ok(n) => n as isize,
                Err(error) => errno::fail(error),
            },
            Err(error) => errno::fail(error),
        },
    }
}

#[allow(unused_variables)]
fn write_open(open: &Using, data: &[u8]) -> Result<usize, c_int> {
    #[cfg(CONFIG_ZVFS_EVENTFD)]
    if matches!(&*open.lock(), Kind::Event(_)) {
        return crate::posix::eventfd::write_event(open, data);
    }
    #[cfg(all(CONFIG_NET_SOCKETS_POSIX_NAMES, CONFIG_NET_SOCKETS))]
    if crate::posix::socket::is_socket(open) {
        return crate::posix::socket::send(open, data, 0, None);
    }
    let flags = open.flags();
    match &mut *open.lock() {
        #[cfg(all(CONFIG_POSIX_FILE_SYSTEM, CONFIG_FILE_SYSTEM))]
        Kind::File(file) => file.write(data, flags),
        #[allow(unreachable_patterns)]
        _ => {
            let _ = flags;
            Err(code::EBADF)
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn isatty(fd: c_int) -> c_int {
    if (0..3).contains(&fd) {
        1
    } else {
        errno::fail::<c_int>(if get(fd).is_ok() { code::ENOTTY } else { code::EBADF });
        0
    }
}

#[unsafe(no_mangle)]
extern "C" fn lseek(fd: c_int, offset: c_long, whence: c_int) -> c_long {
    if (0..3).contains(&fd) {
        return errno::fail(code::ESPIPE);
    }
    let open = match get(fd) {
        Ok(open) => open,
        Err(error) => return errno::fail(error),
    };
    let result: Result<i64, c_int> = match &mut *open.lock() {
        #[cfg(all(CONFIG_POSIX_FILE_SYSTEM, CONFIG_FILE_SYSTEM))]
        Kind::File(file) => file.seek(crate::time::wide(offset), whence),
        #[allow(unreachable_patterns)]
        _ => {
            let _ = (offset, whence);
            Err(code::ESPIPE)
        }
    };
    match result {
        Ok(at) => at as c_long,
        Err(error) => errno::fail(error),
    }
}

#[unsafe(no_mangle)]
extern "C" fn fsync(fd: c_int) -> c_int {
    if (0..3).contains(&fd) {
        hermes::console::drain();
        return 0;
    }
    let open = match get(fd) {
        Ok(open) => open,
        Err(error) => return errno::fail(error),
    };
    let result: Result<(), c_int> = match &mut *open.lock() {
        #[cfg(all(CONFIG_POSIX_FILE_SYSTEM, CONFIG_FILE_SYSTEM))]
        Kind::File(file) => file.sync(),
        #[allow(unreachable_patterns)]
        _ => Err(code::EINVAL),
    };
    match result {
        Ok(()) => 0,
        Err(error) => errno::fail(error),
    }
}

#[unsafe(no_mangle)]
extern "C" fn __hermes_fcntl(fd: c_int, command: c_int, argument: c_long) -> c_int {
    const F_GETFD: c_int = 1;
    const F_SETFD: c_int = 2;
    const F_GETFL: c_int = 3;
    const F_SETFL: c_int = 4;
    if (0..3).contains(&fd) {
        return match command {
            F_GETFL => {
                if fd == 0 {
                    0
                } else {
                    O_WRONLY
                }
            }
            F_GETFD | F_SETFD | F_SETFL => 0,
            _ => errno::fail(code::EINVAL),
        };
    }
    let open = match get(fd) {
        Ok(open) => open,
        Err(error) => return errno::fail(error),
    };
    match command {
        F_GETFL => open.flags(),
        F_SETFL => {
            // Only these change: how it was opened stays as it was.
            let changeable = O_NONBLOCK | O_APPEND;
            open.set_flags(open.flags() & !changeable | argument as c_int & changeable);
            0
        }
        F_GETFD | F_SETFD => 0,
        _ => errno::fail(code::EINVAL),
    }
}

#[cfg(not(all(CONFIG_POSIX_FILE_SYSTEM, CONFIG_FILE_SYSTEM)))]
mod no_files {
    //! Without files, what names one finds none, so that C's stdio still links.
    use super::*;
    use core::ffi::c_char;

    #[unsafe(no_mangle)]
    extern "C" fn __hermes_open(_path: *const c_char, _flags: c_int, _mode: u32) -> c_int {
        errno::fail(code::ENOSYS)
    }

    #[unsafe(no_mangle)]
    extern "C" fn unlink(_path: *const c_char) -> c_int {
        errno::fail(code::ENOSYS)
    }

    #[unsafe(no_mangle)]
    extern "C" fn rmdir(_path: *const c_char) -> c_int {
        errno::fail(code::ENOSYS)
    }

    #[unsafe(no_mangle)]
    extern "C" fn rename(_from: *const c_char, _to: *const c_char) -> c_int {
        errno::fail(code::ENOSYS)
    }

    #[unsafe(no_mangle)]
    extern "C" fn __hermes_dir_open(_path: *const c_char) -> c_int {
        errno::fail(code::ENOSYS)
    }

    #[unsafe(no_mangle)]
    extern "C" fn __hermes_dir_read(_dir: c_int, _index: usize, _out: *mut c_void) -> c_int {
        errno::fail(code::EBADF)
    }

    #[unsafe(no_mangle)]
    extern "C" fn __hermes_dir_close(_dir: c_int) -> c_int {
        errno::fail(code::EBADF)
    }
}

#[unsafe(no_mangle)]
extern "C" fn close(fd: c_int) -> c_int {
    if (0..3).contains(&fd) {
        return 0;
    }
    match release(fd) {
        Ok(()) => 0,
        Err(error) => errno::fail(error),
    }
}
