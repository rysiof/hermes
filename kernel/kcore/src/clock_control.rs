//! Clocks of the things on a machine, as Zephyr's `clock_control` class has them: turn each on and off,
//! and ask how fast it's going.

/// Why a clock request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClockError {
    NoSuchClock,
    /// It can't be done to this clock.
    NotSupported,
    /// Whatever's behind it isn't answering.
    Device,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClockStatus {
    On,
    Off,
    Unknown,
}

/// A clock controller. A device of this class has `&'static dyn ClockControl` as its `api`.
/// Clocks are numbered as the hardware numbers them, which is what a node's `clocks` says.
pub trait ClockControl: Sync {
    fn on(&self, clock: u32) -> Result<(), ClockError>;
    fn off(&self, clock: u32) -> Result<(), ClockError>;
    fn rate(&self, clock: u32) -> Result<u32, ClockError>;
    fn status(&self, _clock: u32) -> ClockStatus {
        ClockStatus::Unknown
    }
    fn set_rate(&self, _clock: u32, _rate: u32) -> Result<u32, ClockError> {
        Err(ClockError::NotSupported)
    }
}

/// One crystal that's just there, as `fixed-clock` is everywhere. There's no turning it off.
#[derive(Clone, Copy, Debug)]
pub struct FixedClock {
    pub rate: u32,
}

impl ClockControl for FixedClock {
    fn on(&self, clock: u32) -> Result<(), ClockError> {
        if clock != 0 {
            Err(ClockError::NoSuchClock)
        } else {
            Ok(())
        }
    }

    fn off(&self, clock: u32) -> Result<(), ClockError> {
        if clock != 0 {
            Err(ClockError::NoSuchClock)
        } else {
            Err(ClockError::NotSupported)
        }
    }

    fn rate(&self, clock: u32) -> Result<u32, ClockError> {
        if clock != 0 {
            Err(ClockError::NoSuchClock)
        } else {
            Ok(self.rate)
        }
    }

    fn status(&self, clock: u32) -> ClockStatus {
        if clock == 0 {
            ClockStatus::On
        } else {
            ClockStatus::Unknown
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crystal_is_always_on_and_only_one_clock() {
        let clock = FixedClock { rate: 25_000_000 };
        assert_eq!(clock.rate(0), Ok(25_000_000));
        assert_eq!(clock.on(0), Ok(()));
        assert_eq!(clock.off(0), Err(ClockError::NotSupported));
        assert_eq!(clock.rate(1), Err(ClockError::NoSuchClock));
        assert_eq!(clock.status(0), ClockStatus::On);
    }
}
