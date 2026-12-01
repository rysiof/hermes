//! `poll` and `select` on descriptors, as Zephyr's `ZVFS_POLL` and `ZVFS_SELECT` (`zsock_poll`, `zsock_select`):
//! sockets by the readiness their kernel sockets keep, which `hermes::poll` waits on all at once, and files and
//! the console's output, which are always ready, as POSIX has regular files be. The console's input is never
//! said to be readable: there's no telling without reading it.

use crate::errno::{self, code};
use crate::fd::{self, Kind};
use crate::posix::socket;
use crate::time;
use core::ffi::{c_int, c_long, c_short, c_ulong};
use hermes::poll::{PollEvent, poll as wait_any};
use hermes::sync::{Event, EventMode};
use hermes::time::Timeout;

pub const POLLIN: c_short = 0x1;
pub const POLLPRI: c_short = 0x2;
pub const POLLOUT: c_short = 0x4;
pub const POLLERR: c_short = 0x8;
pub const POLLHUP: c_short = 0x10;
pub const POLLNVAL: c_short = 0x20;
/// What's said whether asked or not.
const ALWAYS: c_short = POLLERR | POLLHUP | POLLNVAL;
/// The most sockets one call waits on: `ZVFS_POLL_MAX`.
const MAX: usize = hermes_config::ZVFS_POLL_MAX as usize;

/// C's `struct pollfd`.
#[repr(C)]
pub struct PollFd {
    pub fd: c_int,
    pub events: c_short,
    pub revents: c_short,
}

/// What `fd` is ready for now, and the event that says when that changes, for a socket.
fn readiness(fd: c_int) -> (c_short, Option<&'static Event>) {
    if (1..=2).contains(&fd) {
        return (POLLOUT, None);
    }
    if fd == 0 {
        return (0, None);
    }
    let Ok(open) = fd::get(fd) else {
        return (POLLNVAL, None);
    };
    let guard = open.lock();
    #[allow(unreachable_patterns)]
    match &*guard {
        Kind::Socket(socket) => socket::readiness(socket),
        _ => (POLLIN | POLLOUT, None),
    }
}

/// Fills in each entry's `revents` and says how many have any, with each socket that has none, and the bits
/// of its event to wait for, in `waiting`.
fn look(fds: &mut [PollFd], waiting: &mut [(Option<&'static Event>, u32); MAX]) -> Result<usize, c_int> {
    let mut ready = 0;
    let mut sockets = 0;
    for entry in fds.iter_mut() {
        entry.revents = 0;
        if entry.fd < 0 {
            continue;
        }
        let (now, event) = readiness(entry.fd);
        entry.revents = now & (entry.events | ALWAYS);
        if entry.revents != 0 {
            ready += 1;
        } else if let Some(event) = event {
            let mut bits = hermes::net::FAILED;
            if entry.events & POLLIN != 0 {
                bits |= hermes::net::READABLE;
            }
            if entry.events & POLLOUT != 0 {
                bits |= hermes::net::WRITABLE;
            }
            *waiting.get_mut(sockets).ok_or(code::EINVAL)? = (Some(event), bits);
            sockets += 1;
        }
    }
    Ok(ready)
}

/// Waits for any of `fds` to be ready, until `deadline` in nanoseconds of the monotonic clock, or for ever.
pub fn wait(fds: &mut [PollFd], deadline: Option<i64>) -> Result<usize, c_int> {
    loop {
        let mut waiting = [(None, 0); MAX];
        let ready = look(fds, &mut waiting)?;
        let left = deadline.map(|d| d - time::monotonic_nanos());
        if ready > 0 || left.is_some_and(|left| left <= 0) {
            return Ok(ready);
        }
        let timeout = match left {
            None => Timeout::Forever,
            Some(left) => Timeout::from_micros((left as u64).div_ceil(1000)),
        };
        let count = waiting.iter().filter(|(event, _)| event.is_some()).count();
        if count == 0 {
            // Nothing that can change but the time.
            hermes::thread::sleep(left.map_or(1000, |left| (left as u64).div_ceil(1_000_000)).min(1000));
            continue;
        }
        let mut events: [PollEvent; MAX] = core::array::from_fn(|index| match waiting[index] {
            (Some(event), bits) => PollEvent::event(event, bits, EventMode::Any),
            // Never ready, and so never in the way: an event no socket has.
            (None, _) => PollEvent::event(&NEVER, 1, EventMode::Any),
        });
        // Run out of time or not, it's looked at again.
        let _ = wait_any(&mut events[..count], timeout);
    }
}

static NEVER: Event = Event::new();

/// # Safety
/// `fds` is `count` entries C can read and write.
#[unsafe(no_mangle)]
unsafe extern "C" fn poll(fds: *mut PollFd, count: c_ulong, timeout_ms: c_int) -> c_int {
    if fds.is_null() && count > 0 {
        return errno::fail(code::EFAULT);
    }
    let fds = if count == 0 {
        &mut []
    } else {
        // SAFETY: as the caller says.
        unsafe { core::slice::from_raw_parts_mut(fds, count as usize) }
    };
    let deadline = (timeout_ms >= 0).then(|| time::monotonic_nanos() + i64::from(timeout_ms) * 1_000_000);
    match wait(fds, deadline) {
        Ok(ready) => ready as c_int,
        Err(error) => errno::fail(error),
    }
}

/// C's `FD_SETSIZE`, as `<sys/select.h>` has it.
#[cfg(CONFIG_ZVFS_SELECT)]
const SET_SIZE: usize = 256;
#[cfg(CONFIG_ZVFS_SELECT)]
const BITS: usize = c_ulong::BITS as usize;

/// C's `struct timeval`.
#[cfg(CONFIG_ZVFS_SELECT)]
#[repr(C)]
pub struct Timeval {
    /// `time_t`, which is 64 bits everywhere here.
    pub seconds: i64,
    pub micros: c_long,
}

/// # Safety
/// Each set is null or an `fd_set` C can read and write, and `timeout` null or a `struct timeval` it can read.
#[cfg(CONFIG_ZVFS_SELECT)]
#[unsafe(no_mangle)]
unsafe extern "C" fn select(
    count: c_int,
    read: *mut [c_ulong; SET_SIZE / BITS],
    write: *mut [c_ulong; SET_SIZE / BITS],
    except: *mut [c_ulong; SET_SIZE / BITS],
    timeout: *const Timeval,
) -> c_int {
    let Ok(count) = usize::try_from(count) else {
        return errno::fail(code::EINVAL);
    };
    if count > SET_SIZE {
        return errno::fail(code::EINVAL);
    }
    let deadline = if timeout.is_null() {
        None
    } else {
        // SAFETY: as the caller says.
        let timeout = unsafe { timeout.read() };
        if timeout.seconds < 0 || !(0..1_000_000).contains(&timeout.micros) {
            return errno::fail(code::EINVAL);
        }
        Some(
            time::monotonic_nanos() + timeout.seconds.saturating_mul(1_000_000_000) + time::wide(timeout.micros) * 1000,
        )
    };
    // SAFETY: as the caller says, each null or a set.
    let sets = unsafe { [read.as_mut(), write.as_mut(), except.as_mut()] };
    let has = |set: &Option<&mut [c_ulong; SET_SIZE / BITS]>, fd: usize| {
        set.as_ref().is_some_and(|set| set[fd / BITS] & (1 << (fd % BITS)) != 0)
    };
    let mut fds = alloc::vec::Vec::new();
    for fd in 0..count {
        let mut events = 0;
        if has(&sets[0], fd) {
            events |= POLLIN;
        }
        if has(&sets[1], fd) {
            events |= POLLOUT;
        }
        if has(&sets[2], fd) {
            events |= POLLPRI;
        }
        if events != 0 {
            fds.push(PollFd {
                fd: fd as c_int,
                events,
                revents: 0,
            });
        }
    }
    if let Err(error) = wait(&mut fds, deadline) {
        return errno::fail(error);
    }
    if fds.iter().any(|entry| entry.revents & POLLNVAL != 0) {
        return errno::fail(code::EBADF);
    }
    let [read, write, except] = sets;
    let mut ready = 0;
    for (set, wanted) in [
        (read, POLLIN | POLLHUP | POLLERR),
        (write, POLLOUT | POLLERR),
        (except, POLLPRI),
    ] {
        let Some(set) = set else {
            continue;
        };
        set.fill(0);
        for entry in &fds {
            let fd = entry.fd as usize;
            // An error or a hang-up is something to read, as Linux has it, if reading was asked about.
            let asked = match wanted {
                w if w & POLLIN != 0 => entry.events & POLLIN != 0,
                w if w & POLLOUT != 0 => entry.events & POLLOUT != 0,
                _ => entry.events & POLLPRI != 0,
            };
            if asked && entry.revents & wanted != 0 {
                set[fd / BITS] |= 1 << (fd % BITS);
                ready += 1;
            }
        }
    }
    ready
}
