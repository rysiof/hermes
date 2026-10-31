//! Which system state to sleep in.

use super::{SYSTEM_STATES, SystemState};

/// One state's entry from the devicetree's `power-states`, in microseconds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StateInfo {
    pub state: SystemState,
    /// How long it has to last to be worth entering at all.
    pub min_residency_us: u32,
    /// How long it takes to come back from it.
    pub exit_latency_us: u32,
}

/// Counts of why states are currently forbidden. A state is forbidden while its count isn't zero.
#[derive(Clone, Copy, Debug)]
pub struct StateLocks {
    counts: [u32; SYSTEM_STATES],
}

impl StateLocks {
    pub const fn new() -> Self {
        Self {
            counts: [0; SYSTEM_STATES],
        }
    }

    pub fn lock(&mut self, state: SystemState) {
        let count = &mut self.counts[state as usize];
        *count = count.checked_add(1).expect("too many locks on a power state");
    }

    /// Returns false, changing nothing, if the state wasn't locked.
    pub fn unlock(&mut self, state: SystemState) -> bool {
        let count = &mut self.counts[state as usize];
        if *count == 0 {
            return false;
        }
        *count -= 1;
        true
    }

    pub fn is_locked(&self, state: SystemState) -> bool {
        self.counts[state as usize] != 0
    }
}

impl Default for StateLocks {
    fn default() -> Self {
        Self::new()
    }
}

/// Ticks converted to microseconds, saturating, which for "how long is left" just means "long".
pub const fn ticks_to_us(ticks: u64, ticks_per_sec: u64) -> u64 {
    let us = ticks as u128 * 1_000_000 / ticks_per_sec as u128;
    if us > u64::MAX as u128 { u64::MAX } else { us as u64 }
}

/// True if a state would be worth entering, given how long there is until something is due.
fn fits(info: &StateInfo, us_until_due: Option<u64>) -> bool {
    match us_until_due {
        None => true,
        Some(us) => us >= u64::from(info.min_residency_us) + u64::from(info.exit_latency_us),
    }
}

/// The default policy: the deepest state that isn't locked and that there's time for, with nothing
/// due counting as all the time there is. `SoftOff` is never chosen, as a board that turned itself
/// off because nothing was due wouldn't come back. An image asks for that itself, or with its own
/// policy. `Active` means no state fits.
pub fn choose(states: &[StateInfo], locks: &StateLocks, us_until_due: Option<u64>) -> SystemState {
    let mut best = SystemState::Active;
    for info in states {
        if info.state != SystemState::SoftOff
            && info.state > best
            && !locks.is_locked(info.state)
            && fits(info, us_until_due)
        {
            best = info.state;
        }
    }
    best
}

/// Applies an application's override: its choice stands, unless that state is locked, as locks are
/// what a driver uses to keep the system from breaking it. In that case the default policy decides.
pub fn apply_override(
    wanted: SystemState,
    states: &[StateInfo],
    locks: &StateLocks,
    us_until_due: Option<u64>,
) -> SystemState {
    if locks.is_locked(wanted) {
        choose(states, locks, us_until_due)
    } else {
        wanted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    const fn info(state: SystemState, min_residency_us: u32, exit_latency_us: u32) -> StateInfo {
        StateInfo {
            state,
            min_residency_us,
            exit_latency_us,
        }
    }

    const STATES: [StateInfo; 4] = [
        info(SystemState::RuntimeIdle, 0, 0),
        info(SystemState::SuspendToIdle, 1000, 100),
        info(SystemState::Standby, 10_000, 1000),
        info(SystemState::SuspendToRam, 100_000, 10_000),
    ];

    #[test]
    fn exit_latency_counts_towards_the_time_needed() {
        let locks = StateLocks::new();
        assert_eq!(choose(&STATES, &locks, Some(1099)), SystemState::RuntimeIdle);
        assert_eq!(choose(&STATES, &locks, Some(1100)), SystemState::SuspendToIdle);
        assert_eq!(choose(&STATES, &locks, Some(10_999)), SystemState::SuspendToIdle);
        assert_eq!(choose(&STATES, &locks, Some(11_000)), SystemState::Standby);
        assert_eq!(choose(&STATES, &locks, Some(110_000)), SystemState::SuspendToRam);
    }

    #[test]
    fn no_time_at_all_still_fits_a_state_that_costs_nothing() {
        assert_eq!(choose(&STATES, &StateLocks::new(), Some(0)), SystemState::RuntimeIdle);
    }

    #[test]
    fn no_states_at_all_means_active() {
        assert_eq!(choose(&[], &StateLocks::new(), None), SystemState::Active);
    }

    #[test]
    fn nothing_due_takes_the_deepest() {
        assert_eq!(choose(&STATES, &StateLocks::new(), None), SystemState::SuspendToRam);
    }

    #[test]
    fn the_order_of_the_table_doesnt_matter() {
        let mut reversed = STATES;
        reversed.reverse();
        assert_eq!(choose(&reversed, &StateLocks::new(), None), SystemState::SuspendToRam);
        assert_eq!(
            choose(&reversed, &StateLocks::new(), Some(1100)),
            SystemState::SuspendToIdle
        );
    }

    #[test]
    fn soft_off_is_never_chosen_on_its_own() {
        let states = [info(SystemState::RuntimeIdle, 0, 0), info(SystemState::SoftOff, 0, 0)];
        assert_eq!(choose(&states, &StateLocks::new(), None), SystemState::RuntimeIdle);
    }

    #[test]
    fn a_locked_state_is_skipped_for_the_next_one_down() {
        let mut locks = StateLocks::new();
        locks.lock(SystemState::SuspendToRam);
        assert_eq!(choose(&STATES, &locks, None), SystemState::Standby);
        locks.lock(SystemState::SuspendToRam);
        assert!(locks.unlock(SystemState::SuspendToRam));
        assert_eq!(choose(&STATES, &locks, None), SystemState::Standby, "locks count");
        assert!(locks.unlock(SystemState::SuspendToRam));
        assert_eq!(choose(&STATES, &locks, None), SystemState::SuspendToRam);
        assert!(!locks.unlock(SystemState::SuspendToRam), "nothing left to unlock");
    }

    #[test]
    fn locks_beat_an_override() {
        let mut locks = StateLocks::new();
        assert_eq!(
            apply_override(SystemState::SoftOff, &STATES, &locks, None),
            SystemState::SoftOff
        );
        locks.lock(SystemState::SoftOff);
        assert_eq!(
            apply_override(SystemState::SoftOff, &STATES, &locks, None),
            SystemState::SuspendToRam
        );
    }

    #[test]
    fn ticks_convert_and_saturate() {
        assert_eq!(ticks_to_us(5, 1000), 5000);
        assert_eq!(ticks_to_us(1, 3), 333_333);
        assert_eq!(ticks_to_us(u64::MAX, 1), u64::MAX);
    }

    /// Against the obvious way: sort the candidates and take the last.
    #[test]
    fn agrees_with_a_model() {
        for seed in 0..500 {
            let mut rng = Rng::new(seed);
            let mut states: Vec<StateInfo> = Vec::new();
            for &state in &SystemState::ALL[1..] {
                if rng.below(4) != 0 {
                    states.push(info(state, rng.below(2000) as u32, rng.below(500) as u32));
                }
            }
            let mut locks = StateLocks::new();
            for _ in 0..100 {
                let state = SystemState::ALL[rng.below(SYSTEM_STATES as u64) as usize];
                if rng.below(2) == 0 {
                    locks.lock(state);
                } else {
                    locks.unlock(state);
                }
                let us = (rng.below(8) != 0).then(|| rng.below(3000));
                let mut candidates: Vec<SystemState> = states
                    .iter()
                    .filter(|i| {
                        i.state != SystemState::SoftOff
                            && !locks.is_locked(i.state)
                            && us.is_none_or(|us| us >= u64::from(i.min_residency_us + i.exit_latency_us))
                    })
                    .map(|i| i.state)
                    .collect();
                candidates.sort();
                let expected = candidates.last().copied().unwrap_or(SystemState::Active);
                assert_eq!(choose(&states, &locks, us), expected, "seed {seed}");
            }
        }
    }
}
