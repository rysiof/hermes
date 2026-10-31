//! A power domain with nothing behind it but a flag, so that tests of domains run on every board.
//! Real ones switch a regulator or a power gate in their callback, and otherwise look the same.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use hermes_kcore::device::Device;
use hermes_kcore::pm::PmAction;

/// What a simulated domain knows, found through the device's `api`.
pub struct SimPowerDomain {
    powered: AtomicBool,
    switches: AtomicU32,
}

impl SimPowerDomain {
    pub const fn new() -> Self {
        Self {
            powered: AtomicBool::new(true),
            switches: AtomicU32::new(0),
        }
    }

    /// True if the simulated switch is closed.
    pub fn is_powered(&self) -> bool {
        self.powered.load(Relaxed)
    }

    /// How many times the switch has changed.
    pub fn switches(&self) -> u32 {
        self.switches.load(Relaxed)
    }

    fn set(&self, on: bool) {
        self.powered.store(on, Relaxed);
        self.switches.fetch_add(1, Relaxed);
    }
}

impl Default for SimPowerDomain {
    fn default() -> Self {
        Self::new()
    }
}

/// `Suspended` keeps power on, as a suspended device keeps its state.
pub fn action(device: &'static Device, action: PmAction) -> Result<(), i32> {
    let domain = device.api::<SimPowerDomain>().ok_or(-1)?;
    match action {
        PmAction::TurnOn => domain.set(true),
        PmAction::TurnOff => domain.set(false),
        PmAction::Suspend | PmAction::Resume => {}
    }
    Ok(())
}

macro_rules! define_sim_power_domain {
    ($node:ident) => {
        pub mod $node {
            use super::*;

            static STATE: SimPowerDomain = SimPowerDomain::new();

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                pm = action,
                api = &STATE,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_sim_power_domain!(define_sim_power_domain);

/// Referring to this keeps the object file with the device records in the link, as nothing else
/// refers to it, and a linker only takes from an archive what's referred to.
#[inline(never)]
pub fn link() {}
