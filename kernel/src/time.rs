//! Time and timeouts.

use crate::lock::KernelGuard;
use hermes_drivers::timer::{SysTimer, TICK_HZ, Timer};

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
}

/// Rounds up, so a wait is never shorter than requested.
pub const fn millis_to_ticks(ms: u64) -> u64 {
    // Saturating, as a value from user mode can be anything, and "very long" is what it means.
    ms.saturating_mul(TICK_HZ).div_ceil(1000)
}

pub const fn ticks_to_millis(ticks: u64) -> u64 {
    ticks * 1000 / TICK_HZ
}

/// Ticks since boot.
pub fn now() -> u64 {
    let _guard = KernelGuard::lock();
    SysTimer::now()
}

pub fn uptime_millis() -> u64 {
    ticks_to_millis(now())
}

#[cfg(not(CONFIG_MULTITHREADING))]
pub(crate) fn init() {
    SysTimer::init();
    crate::irq::connect(SysTimer::LINE, 0, on_timer_irq).expect("the timer's line is taken");
}

/// Without threads the timer interrupt only needs to end `idle_wait`.
#[cfg(not(CONFIG_MULTITHREADING))]
fn on_timer_irq() {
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

#[cfg(CONFIG_MULTITHREADING)]
pub use crate::thread::sleep;
