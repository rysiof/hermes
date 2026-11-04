//! CPU frequency scaling, after Zephyr's `subsys/cpu_freq`: every `CPU_FREQ_INTERVAL_MS`, the policy
//! measures, picks one of the devicetree's P-states, and the driver is asked for it if it isn't the one
//! already set. See `hermes_kcore::cpu_freq` for the policies, and section 7.48 of docs/DESIGN.md.
//!
//! QEMU has no frequency to scale: on `sifive_u` the driver sets the core PLL's registers, which QEMU
//! keeps, and the CPUs run as fast as they did. So what's shown here is the policy, and the driver
//! reaching its registers; what it would do to power is a model.

use crate::lock::{KCell, KernelGuard};
use crate::sync::Timer;
use hermes_drivers::cpu_freq;
use hermes_kcore::cpu_freq::{Governor, PState, check};

const fn pstates() -> [PState; hermes_dt::cpu_freq::PSTATES.len()] {
    let table = hermes_dt::cpu_freq::PSTATES;
    let mut states = [PState {
        load_threshold: 0,
        frequency_hz: 0,
    }; hermes_dt::cpu_freq::PSTATES.len()];
    let mut index = 0;
    while index < table.len() {
        states[index] = PState {
            load_threshold: table[index].0,
            frequency_hz: table[index].1,
        };
        index += 1;
    }
    states
}

/// The devicetree's P-states, fastest first.
pub static PSTATES: [PState; hermes_dt::cpu_freq::PSTATES.len()] = pstates();

static GOVERNOR: KCell<Governor> = KCell::new(Governor::new());
static TIMER: Timer = Timer::new(Some(evaluate));

/// What the policy measures now, in percent.
#[cfg(CONFIG_CPU_FREQ_POLICY_ON_DEMAND)]
pub fn measure() -> u32 {
    hermes_kcore::cpu_freq::on_demand_percent(crate::cpu_load::permille(true))
}

#[cfg(CONFIG_CPU_FREQ_POLICY_PRESSURE)]
pub fn measure() -> u32 {
    use crate::thread::{ThreadStatus, info};
    // Threads that have ended are no one's pressure.
    let threads = (0..hermes_config::MAX_THREADS as usize)
        .filter_map(info)
        .filter(|info| info.status != ThreadStatus::Exited)
        .map(|info| (info.priority, info.is_current || info.status == ThreadStatus::Ready));
    hermes_kcore::cpu_freq::pressure_percent(threads, hermes_config::CPU_FREQ_POLICY_PRESSURE_LOWEST_PRIO as u8)
}

/// Runs the policy once, as the timer does: the index of the P-state set, if it changed.
pub fn evaluate_now() -> Option<usize> {
    let percent = measure();
    let wanted = {
        let mut guard = KernelGuard::lock();
        GOVERNOR.get(&mut guard.token).update(&PSTATES, percent)?
    };
    if cpu_freq::set(PSTATES[wanted].frequency_hz).is_err() {
        let mut guard = KernelGuard::lock();
        GOVERNOR.get(&mut guard.token).forget();
        return None;
    }
    Some(wanted)
}

fn evaluate() {
    let _ = evaluate_now();
}

/// The P-state last set, by its index in [`PSTATES`].
pub fn current() -> Option<usize> {
    let mut guard = KernelGuard::lock();
    GOVERNOR.get(&mut guard.token).current()
}

/// Allows nothing faster than P-state `index`, as a thermal limit would. Takes effect at the next run.
pub fn set_cap(index: usize) {
    let mut guard = KernelGuard::lock();
    GOVERNOR.get(&mut guard.token).set_cap(index);
}

/// What the driver says the CPU's clock is.
pub fn frequency_hz() -> u32 {
    cpu_freq::get()
}

pub(crate) fn init() {
    // A devicetree whose states are out of order is refused when it's compiled; this is the same
    // check, for what reaches here by any other way.
    assert!(
        check(&PSTATES).is_ok(),
        "CPU_FREQ: the devicetree's P-states are out of order"
    );
    let interval = hermes_config::CPU_FREQ_INTERVAL_MS as u64;
    let _ = TIMER.start(interval, interval);
}
