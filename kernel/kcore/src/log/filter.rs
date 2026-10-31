//! Whether a message goes anywhere: decided once when compiling, and again when logging.

use super::Level;

/// The least serious level a module lets through.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
#[repr(u8)]
pub enum Threshold {
    Off = 0,
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
}

impl Threshold {
    pub const fn from_raw(raw: u8) -> Self {
        match raw {
            0 => Self::Off,
            1 => Self::Error,
            2 => Self::Warn,
            3 => Self::Info,
            _ => Self::Debug,
        }
    }
}

/// Whether a call at `level` stays in the image at all, given `CONFIG_LOG_MAX_LEVEL` and the
/// level its module was declared with.
pub const fn compiled_in(level: Level, global_max: u8, module_ceiling: u8) -> bool {
    level as u8 <= global_max && level as u8 <= module_ceiling
}

/// Whether a call that's in the image logs anything, given its module's level right now.
pub const fn passes(level: Level, current: u8) -> bool {
    level as u8 <= current
}

/// What a module's level becomes when asked for `requested`. Calls above its ceiling aren't in
/// the image, so it can't be raised past that.
pub const fn clamp(requested: Threshold, ceiling: u8) -> Threshold {
    if requested as u8 > ceiling {
        Threshold::from_raw(ceiling)
    } else {
        requested
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVELS: [Level; 4] = [Level::Error, Level::Warn, Level::Info, Level::Debug];

    #[test]
    fn every_combination_agrees_with_counting_up_from_the_most_serious() {
        for level in LEVELS {
            for current in 0..=4u8 {
                let rank = LEVELS.iter().position(|l| *l == level).unwrap() as u8 + 1;
                assert_eq!(passes(level, current), rank <= current, "{level:?} at {current}");
                for ceiling in 0..=4u8 {
                    assert_eq!(compiled_in(level, current, ceiling), rank <= current && rank <= ceiling);
                }
            }
        }
    }

    #[test]
    fn off_stops_everything() {
        for level in LEVELS {
            assert!(!passes(level, Threshold::Off as u8));
            assert!(!compiled_in(level, 0, 4));
            assert!(!compiled_in(level, 4, 0));
        }
    }

    #[test]
    fn a_level_can_only_be_lowered_below_its_ceiling() {
        assert_eq!(clamp(Threshold::Debug, 2), Threshold::Warn);
        assert_eq!(clamp(Threshold::Warn, 2), Threshold::Warn);
        assert_eq!(clamp(Threshold::Error, 2), Threshold::Error);
        assert_eq!(clamp(Threshold::Off, 0), Threshold::Off);
        assert_eq!(clamp(Threshold::Info, 0), Threshold::Off);
    }

    #[test]
    fn thresholds_round_trip() {
        for t in [
            Threshold::Off,
            Threshold::Error,
            Threshold::Warn,
            Threshold::Info,
            Threshold::Debug,
        ] {
            assert_eq!(Threshold::from_raw(t as u8), t);
        }
    }
}
