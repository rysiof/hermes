//! CPU frequency scaling's policies, after Zephyr's `subsys/cpu_freq`: performance states (P-states),
//! each with the load at which it's wanted, and policies that pick one.
//!
//! P-states are in order of decreasing performance and decreasing threshold, as Zephyr has them; Zephyr
//! leaves the order to whoever writes the devicetree, and [`check`] refuses any other. A policy takes the
//! first state whose threshold its measure reaches, and the last, slowest, state if none.
//!
//! - *On demand*: the measure is the CPU's load, in percent, since the last time it was asked.
//! - *Pressure*: the measure is how much of the threads' weight is ready to run, with a thread weighing
//!   more the more urgent it is: `lowest + 1 - priority`, for priorities at or above `lowest`.
//!
//! [`Governor`] remembers what was last set, so that a driver is only asked for a change, as a PLL
//! takes time to lock again, and says where a thermal cap leaves the choice.

/// A performance state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PState {
    /// The load, in percent, at or above which this state is wanted.
    pub load_threshold: u8,
    /// The CPU clock this state asks the driver for.
    pub frequency_hz: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PStateError {
    /// There aren't any.
    Empty,
    /// More than a hundred percent.
    ThresholdTooHigh(usize),
    /// This one's threshold isn't below the one before it's.
    OutOfOrder(usize),
}

/// Whether `states` are fit for a policy: some, each threshold a percentage, and each below the last.
pub fn check(states: &[PState]) -> Result<(), PStateError> {
    if states.is_empty() {
        return Err(PStateError::Empty);
    }
    for (index, state) in states.iter().enumerate() {
        if state.load_threshold > 100 {
            return Err(PStateError::ThresholdTooHigh(index));
        }
        if index > 0 && state.load_threshold >= states[index - 1].load_threshold {
            return Err(PStateError::OutOfOrder(index));
        }
    }
    Ok(())
}

/// The state a measure of `percent` asks for: the first whose threshold it reaches, else the last.
pub fn select(states: &[PState], percent: u32) -> usize {
    states
        .iter()
        .position(|state| percent >= u32::from(state.load_threshold))
        .unwrap_or(states.len() - 1)
}

/// The on-demand policy's measure, from the CPU load in thousandths, as `cpu_load` has it.
pub fn on_demand_percent(load_permille: u32) -> u32 {
    load_permille.min(1000) / 10
}

/// The pressure policy's measure, in percent: the weight of the threads that are ready, of the weight
/// of all of them. Each is its priority, and whether it's ready, which the one asking is. Threads less
/// urgent than `lowest`, the idle thread among them, weigh nothing.
pub fn pressure_percent(threads: impl Iterator<Item = (u8, bool)>, lowest: u8) -> u32 {
    let (mut ready, mut all) = (0u32, 0u32);
    for (priority, is_ready) in threads {
        if priority > lowest {
            continue;
        }
        let weight = u32::from(lowest - priority) + 1;
        all += weight;
        if is_ready {
            ready += weight;
        }
    }
    (ready * 100).checked_div(all).unwrap_or(0)
}

/// What's been set, and what may be.
#[derive(Clone, Copy, Debug, Default)]
pub struct Governor {
    current: Option<usize>,
    /// The fastest state allowed: none faster than this index is ever set.
    cap: usize,
}

impl Governor {
    pub const fn new() -> Self {
        Self { current: None, cap: 0 }
    }

    /// The state for a measure of `percent`, if it isn't the one already set: that's for the driver to
    /// be asked for, and is then what's set.
    pub fn update(&mut self, states: &[PState], percent: u32) -> Option<usize> {
        let wanted = select(states, percent).max(self.cap.min(states.len() - 1));
        if self.current == Some(wanted) {
            return None;
        }
        self.current = Some(wanted);
        Some(wanted)
    }

    /// Allows nothing faster than state `index`, as a thermal limit would.
    pub fn set_cap(&mut self, index: usize) {
        self.cap = index;
    }

    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// Forgets what's set, as after the driver failed to set it.
    pub fn forget(&mut self) {
        self.current = None;
    }
}

/// A PLL setting of an FU540's, and of QEMU's `sifive_u`: reference / (divr + 1) * 2 * (divf + 1) / 2^divq.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fu540Pll {
    pub divr: u32,
    pub divf: u32,
    pub divq: u32,
    /// Of the reference after `divr`, which the PLL's filter has to be told.
    pub range: u32,
    pub frequency_hz: u64,
}

/// What the VCO may run at, and what the reference after `divr` may be, by the FU540's manual.
const VCO_MIN_HZ: u64 = 2_400_000_000;
const VCO_MAX_HZ: u64 = 4_800_000_000;
const POST_DIVR_MIN_HZ: u64 = 7_000_000;
const POST_DIVR_MAX_HZ: u64 = 200_000_000;

impl Fu540Pll {
    /// `COREPLLCFG0`'s value: divr, divf, divq and range, with internal feedback.
    pub fn register(&self) -> u32 {
        const FSE: u32 = 1 << 25;
        self.divr | self.divf << 6 | self.divq << 15 | self.range << 18 | FSE
    }
}

/// The setting nearest to `target_hz` without going over, from a reference of `reference_hz`, or
/// `None` if there isn't one: below what the VCO's slowest over the largest divider gives, say.
pub fn fu540_pll(reference_hz: u64, target_hz: u64) -> Option<Fu540Pll> {
    let mut best: Option<Fu540Pll> = None;
    for divr in 0..64u32 {
        let post = reference_hz / u64::from(divr + 1);
        if !(POST_DIVR_MIN_HZ..=POST_DIVR_MAX_HZ).contains(&post) {
            continue;
        }
        // The filter's range, one to seven, by where the reference after divr is: below 11 MHz is one.
        let range = [11, 18, 30, 50, 80, 130]
            .iter()
            .take_while(|&&mhz| post >= mhz * 1_000_000)
            .count() as u32
            + 1;
        for divq in 1..=6u32 {
            // The VCO is twice post times (divf + 1); the output is that over 2^divq.
            let vco_target = target_hz << divq;
            let divf = (vco_target / (2 * post)).saturating_sub(1).min(511) as u32;
            let vco = 2 * post * u64::from(divf + 1);
            if !(VCO_MIN_HZ..=VCO_MAX_HZ).contains(&vco) {
                continue;
            }
            // divf rounded down, so this is never over the target.
            let frequency_hz = vco >> divq;
            if best.is_none_or(|b| frequency_hz > b.frequency_hz) {
                best = Some(Fu540Pll {
                    divr,
                    divf,
                    divq,
                    range,
                    frequency_hz,
                });
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As Zephyr's examples have them: fast above 80%, medium above 30%, slow below.
    const STATES: [PState; 3] = [
        PState {
            load_threshold: 80,
            frequency_hz: 1_000_000_000,
        },
        PState {
            load_threshold: 30,
            frequency_hz: 500_000_000,
        },
        PState {
            load_threshold: 0,
            frequency_hz: 100_000_000,
        },
    ];

    #[test]
    fn the_first_state_the_load_reaches_is_chosen() {
        assert_eq!(select(&STATES, 100), 0);
        assert_eq!(select(&STATES, 80), 0);
        assert_eq!(select(&STATES, 79), 1);
        assert_eq!(select(&STATES, 30), 1);
        assert_eq!(select(&STATES, 29), 2);
        assert_eq!(select(&STATES, 0), 2);
    }

    #[test]
    fn with_no_threshold_reached_the_slowest_is_chosen() {
        let states = [
            STATES[0],
            PState {
                load_threshold: 50,
                frequency_hz: 1,
            },
        ];
        assert_eq!(select(&states, 10), 1);
    }

    #[test]
    fn states_must_be_in_order_of_threshold() {
        assert_eq!(check(&STATES), Ok(()));
        assert_eq!(check(&[]), Err(PStateError::Empty));
        assert_eq!(check(&[STATES[1], STATES[0]]), Err(PStateError::OutOfOrder(1)));
        assert_eq!(check(&[STATES[1], STATES[1]]), Err(PStateError::OutOfOrder(1)));
        let too_high = PState {
            load_threshold: 101,
            frequency_hz: 1,
        };
        assert_eq!(check(&[too_high]), Err(PStateError::ThresholdTooHigh(0)));
    }

    #[test]
    fn on_demand_is_the_load_in_percent() {
        assert_eq!(on_demand_percent(0), 0);
        assert_eq!(on_demand_percent(799), 79);
        assert_eq!(on_demand_percent(800), 80);
        assert_eq!(on_demand_percent(5000), 100);
    }

    #[test]
    fn pressure_weighs_urgent_threads_more() {
        // Lowest counted is 20: a thread at 10 weighs 11, one at 20 weighs 1, and idle at 31 nothing.
        assert_eq!(
            pressure_percent([(10, true), (20, false), (31, true)].into_iter(), 20),
            91
        );
        assert_eq!(
            pressure_percent([(10, false), (20, true), (31, true)].into_iter(), 20),
            8
        );
        assert_eq!(pressure_percent([(31, true)].into_iter(), 20), 0);
        // Just past the lowest counted weighs nothing either.
        assert_eq!(pressure_percent([(21, true), (20, false)].into_iter(), 20), 0);
        assert_eq!(pressure_percent([(0, true), (0, true)].into_iter(), 0), 100);
    }

    #[test]
    fn the_driver_is_asked_only_for_a_change() {
        let mut governor = Governor::new();
        assert_eq!(governor.update(&STATES, 90), Some(0));
        assert_eq!(governor.update(&STATES, 95), None);
        assert_eq!(governor.update(&STATES, 10), Some(2));
        assert_eq!(governor.current(), Some(2));
        governor.forget();
        assert_eq!(governor.update(&STATES, 10), Some(2));
    }

    #[test]
    fn a_cap_holds_the_choice_down() {
        let mut governor = Governor::new();
        governor.set_cap(1);
        assert_eq!(governor.update(&STATES, 100), Some(1));
        assert_eq!(governor.update(&STATES, 0), Some(2));
        // Past the last state, the last is what's allowed.
        governor.set_cap(7);
        assert_eq!(governor.update(&STATES, 100), None);
    }

    #[test]
    fn the_pll_is_set_within_the_manuals_limits() {
        const REFERENCE: u64 = 33_333_333;
        for target in [1_000_000_000u64, 500_000_000, 100_000_000, 1_500_000_000] {
            let pll = fu540_pll(REFERENCE, target).unwrap();
            let post = REFERENCE / u64::from(pll.divr + 1);
            let vco = 2 * post * u64::from(pll.divf + 1);
            assert!((VCO_MIN_HZ..=VCO_MAX_HZ).contains(&vco), "{target}: VCO {vco}");
            assert!((1..=6).contains(&pll.divq));
            assert_eq!(pll.frequency_hz, vco >> pll.divq);
            assert!(pll.frequency_hz <= target);
            // Within a step of the reference's.
            assert!(target - pll.frequency_hz < 2 * post, "{target}: {}", pll.frequency_hz);
        }
        // The VCO's slowest, 2.4 GHz, over 64, is the least there is.
        assert_eq!(fu540_pll(REFERENCE, 30_000_000), None);
    }

    #[test]
    fn the_register_has_each_field_where_the_manual_puts_it() {
        let pll = Fu540Pll {
            divr: 1,
            divf: 59,
            divq: 2,
            range: 4,
            frequency_hz: 0,
        };
        assert_eq!(pll.register(), 1 | 59 << 6 | 2 << 15 | 4 << 18 | 1 << 25);
    }
}
