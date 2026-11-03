//! Measuring a waveform that comes in, as Zephyr's `pwm_capture` does: its period, its pulse or both, in
//! cycles of the controller's clock, once or for as long as it's left on, each told to a callback.
//!
//! [`Capturer`] is what a driver does with edges: a timer that latches its count at an edge gives it the
//! times, and it works out what to say. Polarity is the pulse's: a normal pulse is the time high, from a
//! rising edge, and its period from one rising edge to the next; an inverted one is the time low, from
//! the falling edges. Nothing's said before the first edge of the right kind, since a capture that's
//! started in the middle of a pulse can't know how long it's been going.
//!
//! A count only goes so far before it wraps. A gap longer than that can't be measured, and is
//! [`CaptureError::Overflow`], as Zephyr's `-ERANGE`; measuring starts again from that edge.

use super::{Polarity, PwmError};

/// What to measure.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureKind {
    Period,
    Pulse,
    Both,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureMode {
    /// One measurement, and then it's off.
    Single,
    /// One after another until it's turned off.
    Continuous,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CaptureConfig {
    pub kind: CaptureKind,
    pub mode: CaptureMode,
    pub polarity: Polarity,
}

impl CaptureConfig {
    pub const fn new(kind: CaptureKind, mode: CaptureMode) -> Self {
        Self {
            kind,
            mode,
            polarity: Polarity::Normal,
        }
    }

    pub const fn inverted(self) -> Self {
        Self {
            polarity: Polarity::Inverted,
            ..self
        }
    }
}

/// A measurement, in cycles: what was asked for, and nothing for what wasn't.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Capture {
    pub period: Option<u32>,
    pub pulse: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureError {
    /// Longer than the counter can count.
    Overflow,
}

/// Told each measurement, with the channel and what was given when it was set up. It may be called from
/// an interrupt.
pub type CaptureCallback = fn(channel: u8, result: Result<Capture, CaptureError>, user: usize);

/// One channel's capture.
#[derive(Clone, Copy, Debug)]
pub struct Capturer {
    config: Option<CaptureConfig>,
    enabled: bool,
    /// The largest gap the counter can measure.
    most: u64,
    /// When the pulse being measured started, at an edge of the right kind.
    started: Option<u64>,
    /// How long that pulse was, once it's ended.
    pulse: Option<u64>,
}

impl Capturer {
    /// For a counter of `bits`, up to 64.
    pub const fn new(bits: u32) -> Self {
        Self {
            config: None,
            enabled: false,
            most: if bits >= 64 { u64::MAX } else { (1 << bits) - 1 },
            started: None,
            pulse: None,
        }
    }

    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Refused while it's on, as Zephyr's is with `-EBUSY`.
    pub fn configure(&mut self, config: CaptureConfig) -> Result<(), PwmError> {
        if self.enabled {
            return Err(PwmError::Busy);
        }
        self.config = Some(config);
        Ok(())
    }

    /// Starts measuring from the next edge. Refused if it's never been configured.
    pub fn enable(&mut self) -> Result<(), PwmError> {
        if self.config.is_none() {
            return Err(PwmError::NotSupported);
        }
        self.enabled = true;
        self.started = None;
        self.pulse = None;
        Ok(())
    }

    pub fn disable(&mut self) {
        self.enabled = false;
    }

    /// The input went to `level` at `time`, in cycles of a count that doesn't wrap: a driver with a
    /// counter that does has to extend it, as it knows when it's wrapped. Returns a measurement if this
    /// finished one.
    pub fn edge(&mut self, time: u64, level: bool) -> Option<Result<Capture, CaptureError>> {
        let config = self.config?;
        if !self.enabled {
            return None;
        }
        let active = level == (config.polarity == Polarity::Normal);
        let result = if active {
            self.active_edge(config.kind, time)
        } else {
            self.inactive_edge(config.kind, time)
        };
        if result.is_some() && config.mode == CaptureMode::Single {
            self.enabled = false;
        }
        result
    }

    fn active_edge(&mut self, kind: CaptureKind, time: u64) -> Option<Result<Capture, CaptureError>> {
        let previous = self.started.replace(time);
        let pulse = self.pulse.take();
        let previous = previous?;
        let period = time.checked_sub(previous)?;
        if period > self.most {
            return Some(Err(CaptureError::Overflow));
        }
        match kind {
            CaptureKind::Period => Some(Ok(Capture {
                period: Some(period as u32),
                pulse: None,
            })),
            // A pulse goes with the period it started, and one that never ended has nothing to say.
            CaptureKind::Both => pulse.map(|pulse| {
                Ok(Capture {
                    period: Some(period as u32),
                    pulse: Some(pulse as u32),
                })
            }),
            CaptureKind::Pulse => None,
        }
    }

    fn inactive_edge(&mut self, kind: CaptureKind, time: u64) -> Option<Result<Capture, CaptureError>> {
        let started = self.started?;
        if self.pulse.is_some() {
            return None;
        }
        let pulse = time.checked_sub(started)?;
        if pulse > self.most {
            self.started = None;
            return Some(Err(CaptureError::Overflow));
        }
        self.pulse = Some(pulse);
        match kind {
            CaptureKind::Pulse => Some(Ok(Capture {
                period: None,
                pulse: Some(pulse as u32),
            })),
            _ => None,
        }
    }
}

/// The edges a PWM output makes, for an emulator to play into a capture: `cycles` periods from `start`,
/// each high for `pulse` of `period` if normal, low if inverted, starting at the pulse.
pub fn edges_of(
    start: u64,
    period: u32,
    pulse: u32,
    polarity: Polarity,
    cycles: usize,
) -> impl Iterator<Item = (u64, bool)> {
    let pulse_level = polarity == Polarity::Normal;
    // A pulse of nothing or of everything makes no edges.
    let has_edges = pulse != 0 && pulse < period;
    (0..cycles).filter(move |_| has_edges).flat_map(move |cycle| {
        let at = start + cycle as u64 * u64::from(period);
        [(at, pulse_level), (at + u64::from(pulse), !pulse_level)]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn run(capturer: &mut Capturer, edges: impl Iterator<Item = (u64, bool)>) -> Vec<Result<Capture, CaptureError>> {
        edges.filter_map(|(time, level)| capturer.edge(time, level)).collect()
    }

    fn configured(kind: CaptureKind, mode: CaptureMode, bits: u32) -> Capturer {
        let mut capturer = Capturer::new(bits);
        capturer.configure(CaptureConfig::new(kind, mode)).unwrap();
        capturer.enable().unwrap();
        capturer
    }

    #[test]
    fn a_period_is_from_one_rising_edge_to_the_next() {
        let mut capturer = configured(CaptureKind::Period, CaptureMode::Continuous, 32);
        let results = run(&mut capturer, edges_of(100, 1000, 250, Polarity::Normal, 4));
        assert_eq!(results.len(), 3);
        assert!(results.iter().all(|r| *r
            == Ok(Capture {
                period: Some(1000),
                pulse: None
            })));
    }

    #[test]
    fn a_pulse_is_the_time_high_or_for_inverted_the_time_low() {
        let mut capturer = configured(CaptureKind::Pulse, CaptureMode::Continuous, 32);
        let results = run(&mut capturer, edges_of(0, 1000, 250, Polarity::Normal, 3));
        assert_eq!(results, std::vec![Ok(Capture { period: None, pulse: Some(250) }); 3]);

        let mut capturer = Capturer::new(32);
        capturer
            .configure(CaptureConfig::new(CaptureKind::Pulse, CaptureMode::Continuous).inverted())
            .unwrap();
        capturer.enable().unwrap();
        // The same signal, seen as inverted, has its pulse the other way round.
        let results = run(&mut capturer, edges_of(0, 1000, 250, Polarity::Normal, 3));
        assert_eq!(results, std::vec![Ok(Capture { period: None, pulse: Some(750) }); 2]);
    }

    #[test]
    fn both_come_together_from_one_cycle() {
        let mut capturer = configured(CaptureKind::Both, CaptureMode::Continuous, 32);
        let mut edges: Vec<_> = edges_of(0, 1000, 300, Polarity::Normal, 2).collect();
        edges.extend(edges_of(2000, 500, 100, Polarity::Normal, 2));
        let results = run(&mut capturer, edges.into_iter());
        assert_eq!(
            results,
            std::vec![
                Ok(Capture {
                    period: Some(1000),
                    pulse: Some(300)
                }),
                Ok(Capture {
                    period: Some(1000),
                    pulse: Some(300)
                }),
                Ok(Capture {
                    period: Some(500),
                    pulse: Some(100)
                }),
            ]
        );
    }

    #[test]
    fn single_says_one_thing_and_stops() {
        let mut capturer = configured(CaptureKind::Period, CaptureMode::Single, 32);
        let results = run(&mut capturer, edges_of(0, 1000, 250, Polarity::Normal, 5));
        assert_eq!(results.len(), 1);
        assert!(!capturer.is_enabled());
        capturer.enable().unwrap();
        assert_eq!(
            run(&mut capturer, edges_of(10_000, 400, 100, Polarity::Normal, 2)).len(),
            1
        );
    }

    #[test]
    fn starting_in_a_pulse_waits_for_the_next() {
        let mut capturer = configured(CaptureKind::Pulse, CaptureMode::Single, 32);
        // A falling edge first, as if it had been high since before it started.
        assert_eq!(capturer.edge(50, false), None);
        assert_eq!(capturer.edge(100, true), None);
        assert_eq!(
            capturer.edge(160, false),
            Some(Ok(Capture {
                period: None,
                pulse: Some(60)
            }))
        );
    }

    #[test]
    fn too_long_for_the_counter_is_an_overflow_and_it_goes_on_from_there() {
        let mut capturer = configured(CaptureKind::Period, CaptureMode::Continuous, 16);
        let results = run(&mut capturer, [(0, true), (70_000, true), (71_000, true)].into_iter());
        assert_eq!(
            results,
            std::vec![
                Err(CaptureError::Overflow),
                Ok(Capture {
                    period: Some(1000),
                    pulse: None
                })
            ]
        );
        let mut capturer = configured(CaptureKind::Pulse, CaptureMode::Continuous, 16);
        let results = run(
            &mut capturer,
            [(0, true), (65_536, false), (70_000, true), (70_010, false)].into_iter(),
        );
        assert_eq!(
            results,
            std::vec![
                Err(CaptureError::Overflow),
                Ok(Capture {
                    period: None,
                    pulse: Some(10)
                })
            ]
        );
        // Exactly as far as it counts is fine.
        let mut capturer = configured(CaptureKind::Period, CaptureMode::Continuous, 16);
        assert_eq!(run(&mut capturer, [(0, true), (65_535, true)].into_iter()).len(), 1);
    }

    #[test]
    fn it_cant_be_changed_while_on_or_turned_on_unset() {
        let mut capturer = Capturer::new(32);
        assert_eq!(capturer.enable(), Err(PwmError::NotSupported));
        capturer
            .configure(CaptureConfig::new(CaptureKind::Period, CaptureMode::Single))
            .unwrap();
        capturer.enable().unwrap();
        assert_eq!(
            capturer.configure(CaptureConfig::new(CaptureKind::Pulse, CaptureMode::Single)),
            Err(PwmError::Busy)
        );
        capturer.disable();
        assert_eq!(capturer.edge(0, true), None);
        assert_eq!(capturer.edge(10, true), None);
    }

    #[test]
    fn always_on_and_always_off_make_no_edges() {
        assert_eq!(edges_of(0, 100, 0, Polarity::Normal, 5).count(), 0);
        assert_eq!(edges_of(0, 100, 100, Polarity::Normal, 5).count(), 0);
        assert_eq!(
            edges_of(0, 100, 10, Polarity::Inverted, 2).collect::<Vec<_>>(),
            std::vec![(0, false), (10, true), (100, false), (110, true)]
        );
    }
}
