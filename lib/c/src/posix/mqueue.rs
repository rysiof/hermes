//! `POSIX_MESSAGE_PASSING`: named queues of `crate::msgq`, by priority, and descriptors for them, each with
//! its own O_NONBLOCK, in tables of `CONFIG_POSIX_MQ_OPEN_MAX`. No `mq_notify`: it takes a signal or a
//! thread to tell, and a queue here tells nobody.

use crate::errno::{self, code};
use crate::msgq::Queue;
use crate::time::{self, CLOCK_REALTIME, Timespec};
use core::ffi::{CStr, c_char, c_int, c_long};
use hermes::lock::{KCell, KernelGuard};
use hermes::time::Timeout;

const MAX: usize = hermes_config::POSIX_MQ_OPEN_MAX as usize;
const NAME_MAX: usize = 32;
const PRIO_MAX: u32 = 32;
const O_ACCMODE: c_int = 0o3;
const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_RDWR: c_int = 0o2;
const O_CREAT: c_int = 0o100;
const O_EXCL: c_int = 0o200;
const O_NONBLOCK: c_int = 0o4000;
/// What a queue made without attributes holds, as Linux's defaults are 10 of 8 KiB, too big here.
const DEFAULT_MAXMSG: usize = 10;
const DEFAULT_MSGSIZE: usize = 128;

#[repr(C)]
pub struct MqAttr {
    mq_flags: c_long,
    mq_maxmsg: c_long,
    mq_msgsize: c_long,
    mq_curmsgs: c_long,
}

#[derive(Clone, Copy)]
struct Named {
    name: [u8; NAME_MAX],
    length: usize,
    queue: &'static Queue,
    opens: u32,
    unlinked: bool,
}

#[derive(Clone, Copy)]
struct Descriptor {
    queue: usize,
    flags: c_int,
}

struct Tables {
    queues: [Option<Named>; MAX],
    descriptors: [Option<Descriptor>; MAX],
}

static TABLES: KCell<Tables> = KCell::new(Tables {
    queues: [None; MAX],
    descriptors: [None; MAX],
});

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

fn find(tables: &Tables, name: &[u8]) -> Option<usize> {
    tables
        .queues
        .iter()
        .position(|q| q.is_some_and(|q| !q.unlinked && &q.name[..q.length] == name))
}

/// Frees a queue nobody has open that's been unlinked.
fn tidy(tables: &mut Tables, index: usize) {
    if let Some(named) = tables.queues[index]
        && named.opens == 0
        && named.unlinked
    {
        tables.queues[index] = None;
        // SAFETY: nobody has it open, so no call is using or waiting on it.
        unsafe { Queue::free(named.queue) };
    }
}

/// # Safety
/// `name` is a C string, and `attr` null or an `mq_attr` C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn __hermes_mq_open(name: *const c_char, flags: c_int, _mode: u32, attr: *const MqAttr) -> c_int {
    // SAFETY: as the caller says.
    let name = match unsafe { name_of(name) } {
        Ok(name) => name,
        Err(error) => return errno::fail(error),
    };
    if !matches!(flags & O_ACCMODE, O_RDONLY | O_WRONLY | O_RDWR) {
        return errno::fail(code::EINVAL);
    }
    let (maxmsg, msgsize) = if attr.is_null() {
        (DEFAULT_MAXMSG, DEFAULT_MSGSIZE)
    } else {
        // SAFETY: as the caller says.
        let attr = unsafe { &*attr };
        (attr.mq_maxmsg as usize, attr.mq_msgsize as usize)
    };
    let existing = {
        let mut guard = KernelGuard::lock();
        find(TABLES.get(&mut guard.token), name)
    };
    let queue = match existing {
        Some(_) if flags & O_CREAT != 0 && flags & O_EXCL != 0 => return errno::fail(code::EEXIST),
        Some(index) => index,
        None if flags & O_CREAT == 0 => return errno::fail(code::ENOENT),
        None => {
            if !attr.is_null()
                && (maxmsg == 0 || msgsize == 0 || maxmsg > c_long::MAX as usize || msgsize > c_long::MAX as usize)
            {
                return errno::fail(code::EINVAL);
            }
            let Some(queue) = Queue::new(msgsize, maxmsg) else {
                return errno::fail(code::ENOMEM);
            };
            let mut guard = KernelGuard::lock();
            let tables = TABLES.get(&mut guard.token);
            let Some(index) = tables.queues.iter().position(Option::is_none) else {
                drop(guard);
                // SAFETY: made just now, and nothing else has it.
                unsafe { Queue::free(queue) };
                return errno::fail(code::ENFILE);
            };
            let mut stored = [0; NAME_MAX];
            stored[..name.len()].copy_from_slice(name);
            tables.queues[index] = Some(Named {
                name: stored,
                length: name.len(),
                queue,
                opens: 0,
                unlinked: false,
            });
            index
        }
    };
    let mut guard = KernelGuard::lock();
    let tables = TABLES.get(&mut guard.token);
    let Some(fd) = tables.descriptors.iter().position(Option::is_none) else {
        return errno::fail(code::EMFILE);
    };
    let Some(named) = &mut tables.queues[queue] else {
        // Unlinked and freed between the look above and now.
        return errno::fail(code::ENOENT);
    };
    named.opens += 1;
    tables.descriptors[fd] = Some(Descriptor { queue, flags });
    fd as c_int
}

/// The queue and flags of a descriptor, or EBADF.
fn descriptor(fd: c_int) -> Result<(&'static Queue, c_int), c_int> {
    let mut guard = KernelGuard::lock();
    let tables = TABLES.get(&mut guard.token);
    let descriptor = usize::try_from(fd)
        .ok()
        .and_then(|fd| tables.descriptors.get(fd).copied().flatten())
        .ok_or(code::EBADF)?;
    let named = tables.queues[descriptor.queue].expect("an open descriptor's queue is there");
    Ok((named.queue, descriptor.flags))
}

#[unsafe(no_mangle)]
extern "C" fn mq_close(fd: c_int) -> c_int {
    let mut guard = KernelGuard::lock();
    let tables = TABLES.get(&mut guard.token);
    let Some(descriptor) = usize::try_from(fd)
        .ok()
        .and_then(|fd| tables.descriptors.get_mut(fd))
        .and_then(Option::take)
    else {
        return errno::fail(code::EBADF);
    };
    if let Some(named) = &mut tables.queues[descriptor.queue] {
        named.opens -= 1;
    }
    tidy(tables, descriptor.queue);
    0
}

/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn mq_unlink(name: *const c_char) -> c_int {
    // SAFETY: as the caller says.
    let name = match unsafe { name_of(name) } {
        Ok(name) => name,
        Err(error) => return errno::fail(error),
    };
    let mut guard = KernelGuard::lock();
    let tables = TABLES.get(&mut guard.token);
    let Some(index) = find(tables, name) else {
        return errno::fail(code::ENOENT);
    };
    if let Some(named) = &mut tables.queues[index] {
        named.unlinked = true;
    }
    tidy(tables, index);
    0
}

/// # Safety
/// `message` is `length` bytes C can read, and `abstime` null or a `struct timespec`.
unsafe fn send(
    fd: c_int,
    message: *const c_char,
    length: usize,
    priority: u32,
    abstime: Option<*const Timespec>,
) -> c_int {
    let (queue, flags) = match descriptor(fd) {
        Ok(found) => found,
        Err(error) => return errno::fail(error),
    };
    if flags & O_ACCMODE == O_RDONLY {
        return errno::fail(code::EBADF);
    }
    if priority >= PRIO_MAX || (message.is_null() && length > 0) {
        return errno::fail(code::EINVAL);
    }
    let message = if length == 0 {
        &[][..]
    } else {
        // SAFETY: as the caller says.
        unsafe { core::slice::from_raw_parts(message.cast::<u8>(), length) }
    };
    let result = if flags & O_NONBLOCK != 0 {
        queue.send(message, priority, Timeout::NoWait)
    } else {
        match abstime {
            None => queue.send(message, priority, Timeout::Forever),
            // Tried first without a deadline, which POSIX says needn't be looked at when there's room.
            Some(abstime) => match queue.send(message, priority, Timeout::NoWait) {
                Err(code::EAGAIN) => {
                    // SAFETY: as the caller says.
                    match unsafe { super::deadline(abstime) } {
                        Ok(deadline) => time::wait_until(CLOCK_REALTIME, deadline, |timeout| {
                            match queue.send(message, priority, timeout) {
                                Err(code::EAGAIN) => Err(code::ETIMEDOUT),
                                result => result,
                            }
                        }),
                        Err(error) => Err(error),
                    }
                }
                result => result,
            },
        }
    };
    match result {
        Ok(()) => 0,
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// `buffer` is `length` bytes C can write, `priority` null or somewhere it can write a priority, and
/// `abstime` null or a `struct timespec`.
unsafe fn receive(
    fd: c_int,
    buffer: *mut c_char,
    length: usize,
    priority: *mut u32,
    abstime: Option<*const Timespec>,
) -> isize {
    let (queue, flags) = match descriptor(fd) {
        Ok(found) => found,
        Err(error) => return errno::fail(error),
    };
    if flags & O_ACCMODE == O_WRONLY {
        return errno::fail(code::EBADF);
    }
    if buffer.is_null() {
        return errno::fail(code::EINVAL);
    }
    // SAFETY: as the caller says.
    let out = unsafe { core::slice::from_raw_parts_mut(buffer.cast::<u8>(), length) };
    let result = if flags & O_NONBLOCK != 0 {
        queue.receive(out, Timeout::NoWait)
    } else {
        match abstime {
            None => queue.receive(out, Timeout::Forever),
            Some(abstime) => match queue.receive(out, Timeout::NoWait) {
                Err(code::EAGAIN) => {
                    // SAFETY: as the caller says.
                    match unsafe { super::deadline(abstime) } {
                        Ok(deadline) => {
                            time::wait_until(CLOCK_REALTIME, deadline, |timeout| match queue.receive(out, timeout) {
                                Err(code::EAGAIN) => Err(code::ETIMEDOUT),
                                result => result,
                            })
                        }
                        Err(error) => Err(error),
                    }
                }
                result => result,
            },
        }
    };
    match result {
        Ok((length, got)) => {
            if !priority.is_null() {
                // SAFETY: as the caller says.
                unsafe { priority.write(got) };
            }
            length as isize
        }
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// As for `send`.
#[unsafe(no_mangle)]
unsafe extern "C" fn mq_send(fd: c_int, message: *const c_char, length: usize, priority: u32) -> c_int {
    // SAFETY: as the caller says.
    unsafe { send(fd, message, length, priority, None) }
}

/// # Safety
/// As for `send`.
#[unsafe(no_mangle)]
unsafe extern "C" fn mq_timedsend(
    fd: c_int,
    message: *const c_char,
    length: usize,
    priority: u32,
    abstime: *const Timespec,
) -> c_int {
    // SAFETY: as the caller says.
    unsafe { send(fd, message, length, priority, Some(abstime)) }
}

/// # Safety
/// As for `receive`.
#[unsafe(no_mangle)]
unsafe extern "C" fn mq_receive(fd: c_int, buffer: *mut c_char, length: usize, priority: *mut u32) -> isize {
    // SAFETY: as the caller says.
    unsafe { receive(fd, buffer, length, priority, None) }
}

/// # Safety
/// As for `receive`.
#[unsafe(no_mangle)]
unsafe extern "C" fn mq_timedreceive(
    fd: c_int,
    buffer: *mut c_char,
    length: usize,
    priority: *mut u32,
    abstime: *const Timespec,
) -> isize {
    // SAFETY: as the caller says.
    unsafe { receive(fd, buffer, length, priority, Some(abstime)) }
}

/// # Safety
/// `attr` is somewhere C can write an `mq_attr`.
#[unsafe(no_mangle)]
unsafe extern "C" fn mq_getattr(fd: c_int, attr: *mut MqAttr) -> c_int {
    let (queue, flags) = match descriptor(fd) {
        Ok(found) => found,
        Err(error) => return errno::fail(error),
    };
    if attr.is_null() {
        return errno::fail(code::EINVAL);
    }
    // SAFETY: as the caller says.
    unsafe {
        attr.write(MqAttr {
            mq_flags: c_long::from(flags & O_NONBLOCK),
            mq_maxmsg: queue.capacity() as c_long,
            mq_msgsize: queue.message_size() as c_long,
            mq_curmsgs: queue.len() as c_long,
        })
    };
    0
}

/// Only O_NONBLOCK changes, as POSIX has it.
///
/// # Safety
/// `attr` is an `mq_attr` C can read, and `old` null or one it can write.
#[unsafe(no_mangle)]
unsafe extern "C" fn mq_setattr(fd: c_int, attr: *const MqAttr, old: *mut MqAttr) -> c_int {
    if attr.is_null() {
        return errno::fail(code::EINVAL);
    }
    if !old.is_null() {
        // SAFETY: as the caller says.
        if unsafe { mq_getattr(fd, old) } != 0 {
            return -1;
        }
    }
    // SAFETY: as the caller says.
    let nonblocking = unsafe { (*attr).mq_flags } & c_long::from(O_NONBLOCK) != 0;
    let mut guard = KernelGuard::lock();
    let tables = TABLES.get(&mut guard.token);
    let Some(Some(descriptor)) = usize::try_from(fd).ok().and_then(|fd| tables.descriptors.get_mut(fd)) else {
        return errno::fail(code::EBADF);
    };
    descriptor.flags = descriptor.flags & !O_NONBLOCK | if nonblocking { O_NONBLOCK } else { 0 };
    0
}
