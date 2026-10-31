//! How busy the CPU has been, after Zephyr's `lib/os/cpu_load`: all the time there was, less what the
//! idle thread had, from telemetry's count of each thread's ticks. So it's as coarse as that is: what
//! happens between two ticks isn't seen, and interrupts count as whichever thread they interrupted.

use crate::lock::{KCell, KernelGuard};
use crate::telemetry;
use crate::thread::{IDLE_THREAD, idle_is_current};
use hermes_drivers::timer::{SysTimer, Timer};
use hermes_kcore::cpu_load::{Meter, Reading};

static METER: KCell<Meter> = KCell::new(Meter::new());

fn reading(guard: &mut KernelGuard) -> Reading {
    let mut idle = telemetry::thread_cpu_ticks(IDLE_THREAD);
    // An interrupt handler can be here with idle running, whose time so far is in no count yet.
    if idle_is_current(guard) {
        idle = idle.wrapping_add(telemetry::ticks_since_switch());
    }
    Reading {
        total: SysTimer::now() as u32,
        idle,
    }
}

/// Thousandths of the time not spent idle since boot or the last time this was asked to `reset`, or
/// zero if no time has gone by since then. Wraps after 2^32 ticks, though it's only the time between
/// resets that has to fit.
pub fn permille(reset: bool) -> u32 {
    let mut guard = KernelGuard::lock();
    let now = reading(&mut guard);
    let meter = METER.get(&mut guard.token);
    let load = meter.load(now).unwrap_or(0);
    if reset {
        meter.reset(now);
    }
    load
}
