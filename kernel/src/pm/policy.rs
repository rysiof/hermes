//! How the idle thread chooses a system power state.

use super::SystemState;
use crate::lock::{KCell, KernelGuard};
use hermes_kcore::pm::policy::{StateInfo, StateLocks, apply_override, choose};

const STATE_COUNT: usize = hermes_dt::power::STATES.len();

/// The devicetree's `power-states`, with an unknown name stopping the build.
const STATES: [StateInfo; STATE_COUNT] = {
    let mut table = [StateInfo {
        state: SystemState::Active,
        min_residency_us: 0,
        exit_latency_us: 0,
    }; STATE_COUNT];
    let mut i = 0;
    while i < STATE_COUNT {
        let (name, min_residency_us, exit_latency_us) = hermes_dt::power::STATES[i];
        table[i] = StateInfo {
            state: SystemState::from_dt_name(name),
            min_residency_us,
            exit_latency_us,
        };
        i += 1;
    }
    table
};

/// This board's states.
pub fn states() -> &'static [StateInfo] {
    &STATES
}

/// A policy of the application's own, given how many microseconds there are until something's due,
/// with `None` meaning nothing is. Runs in the idle thread with interrupts masked, so it can't block.
pub type Policy = fn(Option<u64>) -> SystemState;

struct Inner {
    locks: StateLocks,
    policy: Option<Policy>,
}

static INNER: KCell<Inner> = KCell::new(Inner {
    locks: StateLocks::new(),
    policy: None,
});

/// Forbids a system state until the matching [`state_unlock`], and also forbids `soft_off`, if
/// that's the state. Anything can do this, any number of times: a driver with a transfer going, say,
/// that would break if its clock stopped. Safe from interrupt handlers.
pub fn state_lock(state: SystemState) {
    let mut guard = KernelGuard::lock();
    INNER.get(&mut guard.token).locks.lock(state);
}

/// Gives up a [`state_lock`]. Panics if there's none to give up, as that's a bug that would
/// eventually allow a state something else relies on staying out of.
pub fn state_unlock(state: SystemState) {
    let mut guard = KernelGuard::lock();
    assert!(
        INNER.get(&mut guard.token).locks.unlock(state),
        "{:?} wasn't locked",
        state
    );
}

/// True if a state is forbidden right now.
pub fn is_locked(state: SystemState) -> bool {
    let mut guard = KernelGuard::lock();
    INNER.get(&mut guard.token).locks.is_locked(state)
}

/// Replaces the default policy, or with `None` goes back to it. The default takes the deepest state
/// that isn't locked and for which there's time, and never `SoftOff`. Locks still beat what a policy
/// here returns.
pub fn set_policy(policy: Option<Policy>) {
    let mut guard = KernelGuard::lock();
    INNER.get(&mut guard.token).policy = policy;
}

/// What the policy says now. Called with interrupts masked.
pub(super) fn next_state(us_until_due: Option<u64>) -> SystemState {
    let mut guard = KernelGuard::lock();
    let inner = INNER.get(&mut guard.token);
    let locks = inner.locks;
    match inner.policy {
        Some(policy) => {
            drop(guard);
            apply_override(policy(us_until_due), &STATES, &locks, us_until_due)
        }
        None => choose(&STATES, &locks, us_until_due),
    }
}
