//! Time, for hermes.h and for C's own `time` and `clock`, and the clocks POSIX's calls take. All of it is
//! the system timer's counter since boot; `CLOCK_REALTIME` is that and an offset `clock_settime` moves.

use crate::errno::code;
use core::ffi::{c_int, c_long};
use hermes::lock::{KCell, KernelGuard};
use hermes::time::{self, Timeout};

pub const NANOS_PER_SEC: i64 = 1_000_000_000;
pub const CLOCK_REALTIME: c_int = 0;
pub const CLOCK_MONOTONIC: c_int = 1;
pub const CLOCK_BOOTTIME: c_int = 7;

/// C's `long` as 64 bits: it's 32 on some targets here and 64 on others, so this is a conversion on some and
/// nothing on others.
#[allow(clippy::useless_conversion)]
pub fn wide(value: c_long) -> i64 {
    i64::from(value)
}

/// C's `struct timespec`, with a 64-bit `time_t` everywhere.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: c_long,
}

impl Timespec {
    /// Nanoseconds, if it's a time POSIX allows: no more than 999,999,999 of them past the second.
    pub fn nanos(&self) -> Option<i64> {
        if !(0..NANOS_PER_SEC as c_long).contains(&self.tv_nsec) {
            return None;
        }
        Some(
            self.tv_sec
                .saturating_mul(NANOS_PER_SEC)
                .saturating_add(wide(self.tv_nsec)),
        )
    }

    pub fn from_nanos(nanos: i64) -> Self {
        Self {
            tv_sec: nanos.div_euclid(NANOS_PER_SEC),
            tv_nsec: nanos.rem_euclid(NANOS_PER_SEC) as c_long,
        }
    }
}

/// How far `CLOCK_REALTIME` is ahead of `CLOCK_MONOTONIC`.
/// How far `CLOCK_REALTIME` is ahead of `CLOCK_MONOTONIC`: from the board's RTC, `rtc0`, when it's first
/// asked, if it has one, and otherwise from the Unix epoch at boot, until `clock_settime` says otherwise.
static REALTIME_OFFSET: KCell<Option<i64>> = KCell::new(None);

fn realtime_offset() -> i64 {
    let known = {
        let mut guard = KernelGuard::lock();
        *REALTIME_OFFSET.get(&mut guard.token)
    };
    if let Some(offset) = known {
        return offset;
    }
    let from_rtc = hermes::rtc::system_time()
        .and_then(|time| time.to_unix())
        .map_or(0, |seconds| {
            (seconds as i64).saturating_mul(NANOS_PER_SEC) - monotonic_nanos()
        });
    let mut guard = KernelGuard::lock();
    *REALTIME_OFFSET.get(&mut guard.token).get_or_insert(from_rtc)
}

pub fn monotonic_nanos() -> i64 {
    time::cycles_to_nanos(time::cycles()) as i64
}

/// A clock's time now, or None for a clock that isn't here.
pub fn now(clock: c_int) -> Option<i64> {
    match clock {
        CLOCK_MONOTONIC | CLOCK_BOOTTIME => Some(monotonic_nanos()),
        CLOCK_REALTIME => Some(monotonic_nanos().saturating_add(realtime_offset())),
        _ => None,
    }
}

pub fn set_realtime(nanos: i64) {
    let offset = nanos - monotonic_nanos();
    let mut guard = KernelGuard::lock();
    *REALTIME_OFFSET.get(&mut guard.token) = Some(offset);
}

/// How long until `deadline` on `clock`, as a kernel timeout: none at all once it's passed.
pub fn until(clock: c_int, deadline: i64) -> Timeout {
    let left = deadline.saturating_sub(now(clock).unwrap_or(0));
    if left <= 0 {
        return Timeout::NoWait;
    }
    Timeout::from_micros((left as u64).div_ceil(1000))
}

/// Whether `deadline` on `clock` has come.
pub fn passed(clock: c_int, deadline: i64) -> bool {
    now(clock).is_none_or(|now| now >= deadline)
}

/// Waits for `wait` to stop timing out, giving it the time left until `deadline` each go, and only
/// saying ETIMEDOUT once that's really passed: a kernel timeout is in whole ticks, and comes back at a
/// tick, which can be a little before a deadline between them.
pub fn wait_until<T>(
    clock: c_int,
    deadline: i64,
    mut wait: impl FnMut(Timeout) -> Result<T, c_int>,
) -> Result<T, c_int> {
    loop {
        let timeout = until(clock, deadline);
        match wait(timeout) {
            Err(code::ETIMEDOUT) | Err(code::EBUSY) if !passed(clock, deadline) => continue,
            Err(code::EBUSY) if timeout == Timeout::NoWait => return Err(code::ETIMEDOUT),
            result => return result,
        }
    }
}

/// Sleeps for at least `nanos`, on the monotonic clock.
pub fn sleep_nanos(nanos: i64) {
    let deadline = monotonic_nanos().saturating_add(nanos);
    while !passed(CLOCK_MONOTONIC, deadline) {
        let left = deadline - monotonic_nanos();
        hermes::thread::sleep_us((left.max(0) as u64).div_ceil(1000));
    }
}

#[unsafe(no_mangle)]
extern "C" fn hermes_uptime_ms() -> i64 {
    time::uptime_millis() as i64
}

#[unsafe(no_mangle)]
extern "C" fn hermes_uptime_us() -> u64 {
    time::uptime_micros()
}

#[unsafe(no_mangle)]
extern "C" fn hermes_cycles() -> u64 {
    time::cycles()
}

#[unsafe(no_mangle)]
extern "C" fn hermes_cycles_per_sec() -> u64 {
    time::cycles_per_sec()
}

#[unsafe(no_mangle)]
extern "C" fn hermes_busy_wait_us(us: u32) {
    time::busy_wait_us(us.into());
}

#[unsafe(no_mangle)]
extern "C" fn hermes_sleep_ms(ms: u32) {
    hermes::thread::sleep(ms.into());
}

#[unsafe(no_mangle)]
extern "C" fn hermes_sleep_us(us: u32) {
    hermes::thread::sleep_us(us.into());
}

#[unsafe(no_mangle)]
extern "C" fn hermes_yield() {
    hermes::thread::yield_now();
}

/// C's `time`: seconds of `CLOCK_REALTIME`.
///
/// # Safety
/// `out` is null or somewhere C can write a `time_t`.
#[unsafe(no_mangle)]
unsafe extern "C" fn time(out: *mut i64) -> i64 {
    let seconds = now(CLOCK_REALTIME).unwrap_or(0).div_euclid(NANOS_PER_SEC);
    if !out.is_null() {
        // SAFETY: as the caller says.
        unsafe { out.write(seconds) };
    }
    seconds
}

/// C's `clock`: there's no processor time per process, so it's time since boot, in CLOCKS_PER_SEC.
#[unsafe(no_mangle)]
extern "C" fn clock() -> c_long {
    time::uptime_micros() as c_long
}

#[unsafe(no_mangle)]
extern "C" fn sleep(seconds: u32) -> u32 {
    sleep_nanos(i64::from(seconds) * NANOS_PER_SEC);
    0
}

#[unsafe(no_mangle)]
extern "C" fn usleep(us: core::ffi::c_ulong) -> c_int {
    // POSIX.1-2001 let this refuse a second or more, and glibc doesn't, which is what C ported here expects.
    sleep_nanos((us as i64).saturating_mul(1000));
    0
}

#[unsafe(no_mangle)]
extern "C" fn sched_yield() -> c_int {
    hermes::thread::yield_now();
    0
}
