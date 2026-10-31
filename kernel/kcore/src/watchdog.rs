//! What a watchdog's driver has to decide: which of the timeouts its hardware can do comes closest
//! to what was asked for, and whether it's in a state to do what's asked next.

/// Why a watchdog didn't do what was asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WatchdogError {
    /// This hardware can't do that, such as a reset where nothing is wired to reset.
    NotSupported,
    /// No timeout it can do falls within the window.
    InvalidTimeout,
    /// A timeout is already installed, or it's running and can't be changed.
    Busy,
    /// No timeout has been installed for it to run with.
    NotInstalled,
    /// It isn't running, so there's nothing to feed or disable.
    NotRunning,
    /// No such channel.
    InvalidChannel,
    /// The hardware isn't there.
    NoDevice,
}

/// When a watchdog may expire, if not fed, in milliseconds from the last feed. As in Zephyr's
/// `wdt_window`, though this hardware has no notion of feeding too early, so `min_ms` limits only
/// which timeout gets chosen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Window {
    pub min_ms: u32,
    pub max_ms: u32,
}

impl Window {
    /// Expiring at any time up to `max_ms`, as near to it as can be.
    pub const fn up_to(max_ms: u32) -> Self {
        Self { min_ms: 0, max_ms }
    }

    const fn is_valid(&self) -> bool {
        self.max_ms != 0 && self.min_ms <= self.max_ms
    }
}

const NANOS_PER_MS: u64 = 1_000_000;

/// How many ticks of a `hz` clock come closest to the window from below, for a down counter holding
/// up to `max_ticks`.
pub fn select_ticks(window: Window, hz: u64, max_ticks: u64) -> Result<u64, WatchdogError> {
    if !window.is_valid() || hz == 0 {
        return Err(WatchdogError::InvalidTimeout);
    }
    let longest = u64::from(window.max_ms) * hz / 1000;
    let ticks = longest.min(max_ticks);
    // The shortest time that's still within the window, rounded up, to compare in ticks.
    let shortest = (u64::from(window.min_ms) * hz).div_ceil(1000).max(1);
    if ticks < shortest {
        return Err(WatchdogError::InvalidTimeout);
    }
    Ok(ticks)
}

/// How the Intel 6300ESB should be set up. It counts two stages one after the other, then resets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EsbTimeout {
    /// Counts the fast clock, rather than the slow.
    pub fast_clock: bool,
    /// What goes in each stage's preload register.
    pub preload: u32,
}

/// A tick is 2^15 PCI clocks of 30 ns on the slow clock, and 2^5 on the fast.
const ESB_SLOW_TICK_NS: u64 = (1 << 15) * 30;
const ESB_FAST_TICK_NS: u64 = (1 << 5) * 30;
const ESB_MAX_PRELOAD: u64 = 0xf_ffff;

impl EsbTimeout {
    /// How long until it resets, if not fed, in nanoseconds: two stages of this preload.
    pub const fn bite_ns(&self) -> u64 {
        2 * self.preload as u64
            * if self.fast_clock {
                ESB_FAST_TICK_NS
            } else {
                ESB_SLOW_TICK_NS
            }
    }
}

/// Chooses whichever clock gets closest to the longest time allowed. That's the fast one, for its
/// finer steps, if it can reach that far. Its stages only hold about a second.
pub fn select_esb(window: Window) -> Result<EsbTimeout, WatchdogError> {
    if !window.is_valid() {
        return Err(WatchdogError::InvalidTimeout);
    }
    let longest = u64::from(window.max_ms) * NANOS_PER_MS;
    let shortest = u64::from(window.min_ms) * NANOS_PER_MS;
    let option = |fast_clock, tick: u64| EsbTimeout {
        fast_clock,
        preload: (longest / (2 * tick)).min(ESB_MAX_PRELOAD) as u32,
    };
    let fast = option(true, ESB_FAST_TICK_NS);
    let slow = option(false, ESB_SLOW_TICK_NS);
    let best = if fast.bite_ns() >= slow.bite_ns() { fast } else { slow };
    if best.preload == 0 || best.bite_ns() < shortest {
        return Err(WatchdogError::InvalidTimeout);
    }
    Ok(best)
}

/// An ICH9 TCO timer's tick, the same for every chipset since.
const TCO_TICK_MS: u64 = 600;
/// The hardware ignores anything shorter.
const TCO_MIN_TICKS: u64 = 2;
const TCO_MAX_TICKS: u64 = 0x3ff;

/// How many ticks to give a TCO timer, which has to run out twice to reset.
pub fn select_tco(window: Window) -> Result<u16, WatchdogError> {
    if !window.is_valid() {
        return Err(WatchdogError::InvalidTimeout);
    }
    let ticks = (u64::from(window.max_ms) / (2 * TCO_TICK_MS)).min(TCO_MAX_TICKS);
    if ticks < TCO_MIN_TICKS || tco_bite_ms(ticks as u16) < u64::from(window.min_ms) {
        return Err(WatchdogError::InvalidTimeout);
    }
    Ok(ticks as u16)
}

/// How long until a TCO timer given `ticks` resets, if not fed.
pub const fn tco_bite_ms(ticks: u16) -> u64 {
    2 * ticks as u64 * TCO_TICK_MS
}

/// Where a watchdog is in its life, the same whatever the hardware. There's one channel, as all
/// the hardware here has, and it has to be set up in Zephyr's order: install, then start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lifecycle {
    Idle,
    Installed,
    Running,
}

/// The only channel any of this hardware has.
pub const CHANNEL: usize = 0;

impl Lifecycle {
    pub fn install(&mut self) -> Result<usize, WatchdogError> {
        match self {
            Lifecycle::Idle => {
                *self = Lifecycle::Installed;
                Ok(CHANNEL)
            }
            _ => Err(WatchdogError::Busy),
        }
    }

    pub fn setup(&mut self) -> Result<(), WatchdogError> {
        match self {
            Lifecycle::Idle => Err(WatchdogError::NotInstalled),
            Lifecycle::Installed => {
                *self = Lifecycle::Running;
                Ok(())
            }
            Lifecycle::Running => Err(WatchdogError::Busy),
        }
    }

    pub fn feed(&self, channel: usize) -> Result<(), WatchdogError> {
        if channel != CHANNEL {
            return Err(WatchdogError::InvalidChannel);
        }
        match self {
            Lifecycle::Running => Ok(()),
            _ => Err(WatchdogError::NotRunning),
        }
    }

    /// Stops it, and forgets the timeout, so that a new one has to be installed.
    pub fn disable(&mut self) -> Result<(), WatchdogError> {
        match self {
            Lifecycle::Running => {
                *self = Lifecycle::Idle;
                Ok(())
            }
            Lifecycle::Installed => {
                *self = Lifecycle::Idle;
                Ok(())
            }
            Lifecycle::Idle => Err(WatchdogError::NotRunning),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    fn window(rng: &mut Rng) -> Window {
        let max_ms = 1 + (rng.next() % 2_000_000) as u32;
        let min_ms = if rng.next().is_multiple_of(2) {
            0
        } else {
            (rng.next() % u64::from(max_ms + 1)) as u32
        };
        Window { min_ms, max_ms }
    }

    #[test]
    fn windows_the_wrong_way_round_are_refused() {
        let bad = [Window { min_ms: 5, max_ms: 4 }, Window { min_ms: 0, max_ms: 0 }];
        for w in bad {
            assert_eq!(select_ticks(w, 1000, u64::MAX), Err(WatchdogError::InvalidTimeout));
            assert_eq!(select_esb(w), Err(WatchdogError::InvalidTimeout));
            assert_eq!(select_tco(w), Err(WatchdogError::InvalidTimeout));
        }
    }

    /// Against trying everything: what's chosen is the longest there is within the window.
    #[test]
    fn ticks_are_the_longest_within_the_window() {
        let mut rng = Rng::new(0x51);
        for _ in 0..20_000 {
            let hz = 1 + rng.next() % 100_000;
            let max_ticks = 1 + rng.next() % 1000;
            let w = Window {
                min_ms: (rng.next() % 300) as u32,
                max_ms: (rng.next() % 300) as u32 + 1,
            };
            let best = (1..=max_ticks)
                .filter(|&t| t * 1000 <= u64::from(w.max_ms) * hz && t * 1000 >= u64::from(w.min_ms) * hz)
                .max();
            let got = select_ticks(w, hz, max_ticks);
            if w.min_ms > w.max_ms {
                assert_eq!(got, Err(WatchdogError::InvalidTimeout));
            } else {
                assert_eq!(got.ok(), best, "{:?} at {} Hz up to {}", w, hz, max_ticks);
            }
        }
    }

    /// Against trying what's near the answer on each clock, and the ends of the range.
    #[test]
    fn the_esbs_choice_is_the_closest_inside_the_window() {
        let mut rng = Rng::new(0x52);
        for _ in 0..50_000 {
            let w = window(&mut rng);
            let longest = u64::from(w.max_ms) * NANOS_PER_MS;
            let shortest = u64::from(w.min_ms) * NANOS_PER_MS;
            let mut best: Option<u64> = None;
            for tick in [ESB_FAST_TICK_NS, ESB_SLOW_TICK_NS] {
                let near = longest / (2 * tick);
                for preload in (near.saturating_sub(2)..=near + 2).chain([1, ESB_MAX_PRELOAD]) {
                    let bite = 2 * preload * tick;
                    if (1..=ESB_MAX_PRELOAD).contains(&preload) && bite <= longest && bite >= shortest {
                        best = best.max(Some(bite));
                    }
                }
            }
            match select_esb(w) {
                Ok(choice) => {
                    assert_eq!(Some(choice.bite_ns()), best, "{:?} {:?}", w, choice);
                    assert!(choice.preload >= 1 && u64::from(choice.preload) <= ESB_MAX_PRELOAD);
                }
                Err(_) => assert_eq!(best, None, "{:?}", w),
            }
        }
    }

    #[test]
    fn the_esbs_limits() {
        // A stage holds about 1 ms * 2^20, so two make about 2062 s.
        let most = select_esb(Window::up_to(u32::MAX)).unwrap();
        assert!(!most.fast_clock);
        assert_eq!(most.preload, 0xf_ffff);
        // Past what the slow clock can reach, it does what it can, unless told that isn't enough.
        assert_eq!(
            select_esb(Window {
                min_ms: 3_000_000,
                max_ms: u32::MAX
            }),
            Err(WatchdogError::InvalidTimeout)
        );
        // By the numbers in QEMU's and Intel's description.
        let second = select_esb(Window::up_to(1000)).unwrap();
        assert!(second.fast_clock);
        assert_eq!(second.preload, 520_833);
        assert_eq!(second.bite_ns(), 2 * 520_833 * 960);
        let slow = select_esb(Window::up_to(10_000)).unwrap();
        assert!(!slow.fast_clock);
        assert_eq!(slow.preload, 5086);
    }

    #[test]
    fn every_tco_timeout_against_trying_them_all() {
        for max_ms in (1..1_400_000).step_by(97) {
            for min_ms in [0, max_ms / 2, max_ms] {
                let w = Window { min_ms, max_ms };
                let best = (TCO_MIN_TICKS..=TCO_MAX_TICKS)
                    .rev()
                    .map(|t| t as u16)
                    .find(|&t| tco_bite_ms(t) <= u64::from(max_ms));
                let best = best.filter(|&t| tco_bite_ms(t) >= u64::from(min_ms));
                assert_eq!(select_tco(w).ok(), best, "{:?}", w);
            }
        }
        assert_eq!(select_tco(Window::up_to(2399)), Err(WatchdogError::InvalidTimeout));
        assert_eq!(select_tco(Window::up_to(2400)), Ok(2));
        assert_eq!(select_tco(Window::up_to(u32::MAX)), Ok(0x3ff));
    }

    #[test]
    fn the_life_of_a_watchdog_against_a_model() {
        #[derive(Clone, Copy, PartialEq)]
        enum Model {
            Nothing,
            Timeout,
            Going,
        }
        let mut rng = Rng::new(0x53);
        let mut model = Model::Nothing;
        let mut real = Lifecycle::Idle;
        for _ in 0..50_000 {
            match rng.next() % 4 {
                0 => {
                    let got = real.install();
                    if model == Model::Nothing {
                        assert_eq!(got, Ok(CHANNEL));
                        model = Model::Timeout;
                    } else {
                        assert_eq!(got, Err(WatchdogError::Busy));
                    }
                }
                1 => {
                    let got = real.setup();
                    match model {
                        Model::Nothing => assert_eq!(got, Err(WatchdogError::NotInstalled)),
                        Model::Timeout => {
                            assert_eq!(got, Ok(()));
                            model = Model::Going;
                        }
                        Model::Going => assert_eq!(got, Err(WatchdogError::Busy)),
                    }
                }
                2 => {
                    let expected = if model == Model::Going {
                        Ok(())
                    } else {
                        Err(WatchdogError::NotRunning)
                    };
                    assert_eq!(real.feed(CHANNEL), expected);
                    assert_eq!(real.feed(CHANNEL + 1), Err(WatchdogError::InvalidChannel));
                }
                _ => {
                    let got = real.disable();
                    if model == Model::Nothing {
                        assert_eq!(got, Err(WatchdogError::NotRunning));
                    } else {
                        assert_eq!(got, Ok(()));
                        model = Model::Nothing;
                    }
                }
            }
        }
    }
}
