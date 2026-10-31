//! Power management's decisions: device states, the domain tree, runtime usage counts, and which
//! system state to sleep in. The kernel holds the devices and calls the drivers; what's here says
//! what should happen, in what order, and what to refuse.

pub mod policy;
pub mod tree;

/// A device's power state.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum PowerState {
    /// Powered and working.
    Active = 0,
    /// Its action callback is running, on the way to `Suspended` or `Off`.
    Suspending = 1,
    /// Powered, keeping its state, and not working.
    Suspended = 2,
    /// Its action callback is running, on the way to `Active` or `Suspended`.
    Resuming = 3,
    /// Without power. It has lost its state.
    Off = 4,
}

impl PowerState {
    #[doc(hidden)]
    pub const fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::Suspending,
            2 => Self::Suspended,
            3 => Self::Resuming,
            4 => Self::Off,
            _ => Self::Active,
        }
    }
}

/// What a driver's power callback is asked to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PmAction {
    /// `Active` to `Suspended`: stop working, keep state.
    Suspend,
    /// `Suspended` to `Active`.
    Resume,
    /// `Off` to `Suspended`: power has arrived, so bring the hardware to a known state.
    TurnOn,
    /// `Suspended` to `Off`: power is about to go.
    TurnOff,
}

/// Why a power operation didn't happen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PmError {
    /// A usage count is held on it or something below it, or something below it is active.
    Busy,
    /// Its driver has no power callback.
    NotSupported,
    /// It hasn't started, or starting it failed.
    NotReady,
    /// It can't do that from the state it's in.
    InvalidState,
    /// The domain it's in isn't active.
    DomainNotActive,
    /// More puts than gets.
    NotHeld,
    /// Not possible from an interrupt handler.
    InInterrupt,
    /// The driver's callback failed with this code. The device stays as it was.
    Driver(i32),
}

/// What a device goes back to when power returns, having lost it because of a domain above it.
/// `Keep` means it wasn't affected by that, so stays as it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Restore {
    Keep = 0,
    ToActive = 1,
    ToSuspended = 2,
}

impl Restore {
    #[doc(hidden)]
    pub const fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::ToActive,
            2 => Self::ToSuspended,
            _ => Self::Keep,
        }
    }
}

/// The state machine: what `action` does from `state`, as the state while it runs and the state
/// afterwards. `None` if it can't be done from there.
pub const fn transition(state: PowerState, action: PmAction) -> Option<(PowerState, PowerState)> {
    match (state, action) {
        (PowerState::Active, PmAction::Suspend) => Some((PowerState::Suspending, PowerState::Suspended)),
        (PowerState::Suspended, PmAction::Resume) => Some((PowerState::Resuming, PowerState::Active)),
        (PowerState::Suspended, PmAction::TurnOff) => Some((PowerState::Suspending, PowerState::Off)),
        (PowerState::Off, PmAction::TurnOn) => Some((PowerState::Resuming, PowerState::Suspended)),
        _ => None,
    }
}

/// A system power state, in order of how deep it is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(u8)]
pub enum SystemState {
    /// Running, or waiting for an interrupt with nothing else changed.
    Active = 0,
    /// The CPU waits for an interrupt, and notifiers are told.
    RuntimeIdle = 1,
    /// Devices are suspended as well.
    SuspendToIdle = 2,
    /// Devices are suspended, and on hardware more would stop.
    Standby = 3,
    /// Devices are suspended, and on hardware only RAM would keep power.
    SuspendToRam = 4,
    /// The machine turns off, and starts again as a cold boot.
    SoftOff = 5,
}

/// Number of [`SystemState`]s.
pub const SYSTEM_STATES: usize = 6;

impl SystemState {
    /// Every state, shallowest first.
    pub const ALL: [SystemState; SYSTEM_STATES] = [
        Self::Active,
        Self::RuntimeIdle,
        Self::SuspendToIdle,
        Self::Standby,
        Self::SuspendToRam,
        Self::SoftOff,
    ];

    #[doc(hidden)]
    pub const fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::RuntimeIdle,
            2 => Self::SuspendToIdle,
            3 => Self::Standby,
            4 => Self::SuspendToRam,
            5 => Self::SoftOff,
            _ => Self::Active,
        }
    }

    /// True if entering this state suspends devices.
    pub const fn suspends_devices(self) -> bool {
        (self as u8) >= (Self::SuspendToIdle as u8)
    }

    /// The name the devicetree's `power-state-name` gives it. `const` so that a table of states
    /// can be built from the devicetree at compile time, where an unknown name stops the build.
    pub const fn from_dt_name(name: &str) -> Self {
        let bytes = name.as_bytes();
        let names: [(&[u8], SystemState); 5] = [
            (b"runtime-idle", Self::RuntimeIdle),
            (b"suspend-to-idle", Self::SuspendToIdle),
            (b"standby", Self::Standby),
            (b"suspend-to-ram", Self::SuspendToRam),
            (b"soft-off", Self::SoftOff),
        ];
        let mut i = 0;
        while i < names.len() {
            if bytes_equal(bytes, names[i].0) {
                return names[i].1;
            }
            i += 1;
        }
        panic!("unknown power-state-name in the devicetree");
    }
}

const fn bytes_equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [PowerState; 5] = [
        PowerState::Active,
        PowerState::Suspending,
        PowerState::Suspended,
        PowerState::Resuming,
        PowerState::Off,
    ];
    const ACTIONS: [PmAction; 4] = [PmAction::Suspend, PmAction::Resume, PmAction::TurnOn, PmAction::TurnOff];

    #[test]
    fn only_the_four_transitions_exist() {
        let mut allowed = 0;
        for state in STATES {
            for action in ACTIONS {
                allowed += usize::from(transition(state, action).is_some());
            }
        }
        assert_eq!(allowed, 4);
        assert_eq!(
            transition(PowerState::Active, PmAction::Suspend),
            Some((PowerState::Suspending, PowerState::Suspended))
        );
        assert_eq!(
            transition(PowerState::Suspended, PmAction::Resume),
            Some((PowerState::Resuming, PowerState::Active))
        );
        assert_eq!(
            transition(PowerState::Suspended, PmAction::TurnOff),
            Some((PowerState::Suspending, PowerState::Off))
        );
        assert_eq!(
            transition(PowerState::Off, PmAction::TurnOn),
            Some((PowerState::Resuming, PowerState::Suspended))
        );
    }

    #[test]
    fn nothing_starts_from_a_state_in_transition() {
        for action in ACTIONS {
            assert_eq!(transition(PowerState::Suspending, action), None);
            assert_eq!(transition(PowerState::Resuming, action), None);
        }
    }

    #[test]
    fn raw_values_round_trip() {
        for state in STATES {
            assert_eq!(PowerState::from_raw(state as u8), state);
        }
        for state in SystemState::ALL {
            assert_eq!(SystemState::from_raw(state as u8), state);
        }
        for restore in [Restore::Keep, Restore::ToActive, Restore::ToSuspended] {
            assert_eq!(Restore::from_raw(restore as u8), restore);
        }
    }

    #[test]
    fn devicetree_names_map_to_states() {
        assert_eq!(SystemState::from_dt_name("runtime-idle"), SystemState::RuntimeIdle);
        assert_eq!(SystemState::from_dt_name("suspend-to-idle"), SystemState::SuspendToIdle);
        assert_eq!(SystemState::from_dt_name("standby"), SystemState::Standby);
        assert_eq!(SystemState::from_dt_name("suspend-to-ram"), SystemState::SuspendToRam);
        assert_eq!(SystemState::from_dt_name("soft-off"), SystemState::SoftOff);
    }

    #[test]
    fn only_deep_states_suspend_devices() {
        assert!(!SystemState::Active.suspends_devices());
        assert!(!SystemState::RuntimeIdle.suspends_devices());
        assert!(SystemState::SuspendToIdle.suspends_devices());
        assert!(SystemState::Standby.suspends_devices());
        assert!(SystemState::SuspendToRam.suspends_devices());
        assert!(SystemState::SoftOff.suspends_devices());
    }
}
