//! Time and timeouts.
//!
//! The kernel counts time in ticks, `CONFIG_SYS_CLOCK_TICKS_PER_SEC` of them a second, and every
//! timeout and sleep is a whole number of them. Durations in milliseconds, microseconds or a
//! [`Duration`] are rounded up to whole ticks, so nothing is ever early. Ticks cost nothing while
//! nothing is due, as the timer is tickless, so a finer tick only costs arithmetic: at 100,000 a
//! second a sleep can be 10 microseconds. Finer than that, [`cycles`] reads the timer's own counter,
//! and [`busy_wait_us`] spins on it. Section 7.31 of the design has why.

use crate::lock::KernelGuard;
use core::sync::atomic::{AtomicU32, Ordering};
use core::time::Duration;
use hermes_drivers::timer::{SysTimer, TICK_HZ, Timer};
use hermes_kcore::clock::{scale_down, scale_up};

const MICROS_PER_SEC: u64 = 1_000_000;
const NANOS_PER_SEC: u64 = 1_000_000_000;

/// How long a blocking call may wait.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Timeout {
    /// Fail immediately rather than block. The only choice in an interrupt handler.
    NoWait,
    Forever,
    Ticks(u64),
}

impl Timeout {
    pub const fn from_millis(ms: u64) -> Self {
        Self::Ticks(millis_to_ticks(ms))
    }

    /// At least `us` microseconds, as whole ticks.
    pub const fn from_micros(us: u64) -> Self {
        Self::Ticks(micros_to_ticks(us))
    }

    pub const fn from_ticks(ticks: u64) -> Self {
        Self::Ticks(ticks)
    }

    /// At least that long, as whole ticks.
    pub const fn from_duration(duration: Duration) -> Self {
        Self::Ticks(duration_to_ticks(duration))
    }
}

impl From<Duration> for Timeout {
    fn from(duration: Duration) -> Self {
        Self::from_duration(duration)
    }
}

/// Rounds up, so a wait is never shorter than requested.
pub const fn millis_to_ticks(ms: u64) -> u64 {
    // Saturating, as a value from user mode can be anything, and "very long" is what it means.
    ms.saturating_mul(TICK_HZ).div_ceil(1000)
}

pub const fn ticks_to_millis(ticks: u64) -> u64 {
    ticks * 1000 / TICK_HZ
}

/// Rounds up, as [`millis_to_ticks`] does, and saturates.
pub const fn micros_to_ticks(us: u64) -> u64 {
    scale_up(us, MICROS_PER_SEC, TICK_HZ)
}

pub const fn ticks_to_micros(ticks: u64) -> u64 {
    scale_down(ticks, TICK_HZ, MICROS_PER_SEC)
}

/// Rounds up, and saturates.
pub const fn duration_to_ticks(duration: Duration) -> u64 {
    let ticks = (duration.as_nanos() * TICK_HZ as u128).div_ceil(NANOS_PER_SEC as u128);
    if ticks > u64::MAX as u128 {
        u64::MAX
    } else {
        ticks as u64
    }
}

/// Ticks since boot.
pub fn now() -> u64 {
    let _guard = KernelGuard::lock();
    SysTimer::now()
}

pub fn uptime_millis() -> u64 {
    ticks_to_millis(now())
}

/// The system timer's own counter, which ticks are counted from, so finer than they are. How fine is
/// [`cycles_per_sec`]: from 32,768 a second on `qemu_riscv32_xip` to the time stamp counter's GHz on
/// x86. On `native_sim` it's ticks, as the simulator has nothing finer.
pub fn cycles() -> u64 {
    let _guard = KernelGuard::lock();
    SysTimer::cycles()
}

pub fn cycles_per_sec() -> u64 {
    SysTimer::frequency()
}

pub fn cycles_to_micros(cycles: u64) -> u64 {
    scale_down(cycles, cycles_per_sec(), MICROS_PER_SEC)
}

pub fn cycles_to_nanos(cycles: u64) -> u64 {
    scale_down(cycles, cycles_per_sec(), NANOS_PER_SEC)
}

/// Rounds up.
pub fn micros_to_cycles(us: u64) -> u64 {
    scale_up(us, MICROS_PER_SEC, cycles_per_sec())
}

/// The count at which `tick` begins.
pub fn cycles_at_tick(tick: u64) -> u64 {
    scale_up(tick, TICK_HZ, cycles_per_sec())
}

/// The first tick to begin at least `us` microseconds from now, by the timer's counter: what a sleep
/// that long waits for, so that it's never short by the part of a tick already gone, and never more
/// than a tick long. A sleep in milliseconds or ticks counts whole ticks from the start of this one,
/// as it always has, so it can be short by up to a tick.
pub fn tick_after_us(us: u64) -> u64 {
    let _guard = KernelGuard::lock();
    let at = SysTimer::cycles().saturating_add(micros_to_cycles(us));
    scale_up(at, SysTimer::frequency(), TICK_HZ)
}

/// As [`tick_after_us`], for a [`Duration`].
pub fn tick_after(duration: Duration) -> u64 {
    let _guard = KernelGuard::lock();
    let wait = (duration.as_nanos() * u128::from(SysTimer::frequency())).div_ceil(u128::from(NANOS_PER_SEC));
    let at = SysTimer::cycles().saturating_add(if wait > u64::MAX as u128 { u64::MAX } else { wait as u64 });
    scale_up(at, SysTimer::frequency(), TICK_HZ)
}

/// Time since boot, as finely as the timer's counter has it.
pub fn uptime_micros() -> u64 {
    cycles_to_micros(cycles())
}

/// As [`uptime_micros`], as a [`Duration`].
pub fn uptime() -> Duration {
    Duration::from_nanos(cycles_to_nanos(cycles()))
}

/// Spins for at least `us` microseconds, on the timer's counter, without giving up the CPU, as
/// Zephyr's `k_busy_wait` does. It can be called with interrupts masked or in a handler, for as long
/// as the timer can count without its interrupt: about two thirds of a second on SysTick, which is the
/// least. On `native_sim`, time only passes as interrupts are let in, so masked it never ends.
pub fn busy_wait_us(us: u64) {
    let wait = micros_to_cycles(us);
    let start = cycles();
    while cycles() - start < wait {
        core::hint::spin_loop();
    }
}

/// As [`busy_wait_us`], for a [`Duration`], to the nanosecond the counter allows.
pub fn busy_wait(duration: Duration) {
    let nanos = duration.as_nanos();
    let wait = (nanos * u128::from(cycles_per_sec())).div_ceil(u128::from(NANOS_PER_SEC));
    let wait = if wait > u64::MAX as u128 { u64::MAX } else { wait as u64 };
    let start = cycles();
    while cycles() - start < wait {
        core::hint::spin_loop();
    }
}

/// Timer interrupts so far, which only the kernel's lock writes.
static TIMER_INTERRUPTS: AtomicU32 = AtomicU32::new(0);

/// Counts one, with the kernel's lock held.
pub(crate) fn count_timer_interrupt(_guard: &mut KernelGuard) {
    let count = TIMER_INTERRUPTS.load(Ordering::Relaxed);
    TIMER_INTERRUPTS.store(count.wrapping_add(1), Ordering::Relaxed);
}

/// How many times the system timer has interrupted since boot, which is how a tickless kernel shows
/// it's idle: only as often as something is due, and as the timer's width needs.
pub fn timer_interrupts() -> u32 {
    TIMER_INTERRUPTS.load(Ordering::Relaxed)
}

#[cfg(not(CONFIG_MULTITHREADING))]
pub(crate) fn init() {
    SysTimer::init();
    crate::irq::connect(SysTimer::LINE, 0, on_timer_irq).expect("the timer's line is taken");
}

/// Without threads the timer interrupt only needs to end `idle_wait`.
#[cfg(not(CONFIG_MULTITHREADING))]
fn on_timer_irq() {
    {
        let mut guard = KernelGuard::lock();
        count_timer_interrupt(&mut guard);
    }
    SysTimer::on_interrupt();
    #[cfg(CONFIG_WORKQUEUE)]
    crate::workq::on_timer();
}

/// Without threads, wait for an interrupt until `tick`.
#[cfg(not(CONFIG_MULTITHREADING))]
pub fn sleep_until(tick: u64) {
    #[cfg(not(CONFIG_PM))]
    use crate::{Arch, Cpu};
    loop {
        let _guard = KernelGuard::lock();
        if SysTimer::now() >= tick {
            return;
        }
        SysTimer::set_alarm(tick);
        #[cfg(CONFIG_PM)]
        crate::pm::system::idle(Some(tick));
        #[cfg(not(CONFIG_PM))]
        Cpu::idle_wait();
    }
}

/// Blocks the caller for at least `ms` milliseconds.
#[cfg(not(CONFIG_MULTITHREADING))]
pub fn sleep(ms: u64) {
    sleep_until(now() + millis_to_ticks(ms));
}

/// Blocks the caller for at least `us` microseconds, and less than a tick more: see [`tick_after_us`].
pub fn sleep_us(us: u64) {
    sleep_until(tick_after_us(us));
}

/// As [`sleep_us`], for a [`Duration`].
pub fn sleep_for(duration: Duration) {
    sleep_until(tick_after(duration));
}

#[cfg(CONFIG_MULTITHREADING)]
pub use crate::thread::{sleep, sleep_until};
