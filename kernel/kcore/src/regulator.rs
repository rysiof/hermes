//! Regulators, as Zephyr's class has them: whoever needs one enables it, and it stays on until they've all
//! said they're done. The one that's here is `regulator-fixed`: one voltage, and maybe a pin that turns it on.

/// Why a regulator request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegulatorError {
    /// It's always on, and can't go off.
    AlwaysOn,
    /// More disables than enables, which is somebody's bug.
    NotEnabled,
    /// The hardware that turns it on said no.
    Device,
    NotSupported,
}

/// A regulator. A device of this class has `&'static dyn Regulator` as its `api`.
pub trait Regulator: Sync {
    fn enable(&self) -> Result<(), RegulatorError>;
    fn disable(&self) -> Result<(), RegulatorError>;
    fn is_enabled(&self) -> bool;
    fn microvolts(&self) -> Result<u32, RegulatorError>;
}

/// Who's asked for it, and what that means for its pin.
#[derive(Clone, Copy, Debug)]
pub struct EnableCount {
    count: u32,
    always_on: bool,
}

/// What to do with the hardware.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    TurnOn,
    TurnOff,
    Nothing,
}

impl EnableCount {
    pub const fn new(always_on: bool) -> Self {
        Self { count: 0, always_on }
    }

    pub const fn is_enabled(&self) -> bool {
        self.always_on || self.count > 0
    }

    pub fn enable(&mut self) -> Change {
        self.count += 1;
        if self.count == 1 && !self.always_on {
            Change::TurnOn
        } else {
            Change::Nothing
        }
    }

    pub fn disable(&mut self) -> Result<Change, RegulatorError> {
        if self.always_on {
            return Err(RegulatorError::AlwaysOn);
        }
        if self.count == 0 {
            return Err(RegulatorError::NotEnabled);
        }
        self.count -= 1;
        Ok(if self.count == 0 {
            Change::TurnOff
        } else {
            Change::Nothing
        })
    }

    /// For when the hardware refused what it was told to do.
    pub fn undo_enable(&mut self) {
        self.count = self.count.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_on_and_the_last_off_do_anything() {
        let mut count = EnableCount::new(false);
        assert!(!count.is_enabled());
        assert_eq!(count.enable(), Change::TurnOn);
        assert_eq!(count.enable(), Change::Nothing);
        assert_eq!(count.disable(), Ok(Change::Nothing));
        assert!(count.is_enabled());
        assert_eq!(count.disable(), Ok(Change::TurnOff));
        assert_eq!(count.disable(), Err(RegulatorError::NotEnabled));
    }

    #[test]
    fn always_on_is_always_on() {
        let mut count = EnableCount::new(true);
        assert!(count.is_enabled());
        assert_eq!(count.enable(), Change::Nothing);
        assert_eq!(count.disable(), Err(RegulatorError::AlwaysOn));
    }
}
