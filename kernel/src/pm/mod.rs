//! Power management: of devices one at a time ([`device`]), of the domains that supply them
//! ([`domain`]), and of the whole system when it's idle ([`system`], [`policy`]).
//!
//! The decisions are all in `hermes_kcore::pm`. What's here gives them the real devices.

pub mod device;
pub mod domain;
pub mod policy;
pub mod system;

pub use hermes_kcore::pm::{PmAction, PmError, PowerState, SystemState};
