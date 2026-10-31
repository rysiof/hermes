//! The statistics themselves, which exist with or without `CONFIG_TELEMETRY`, though nothing can
//! read them then. See `stats_group!`.

use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
pub use hermes_kcore::telemetry::Kind;

/// One number. An update is one atomic operation, so it's as safe in a handler as anywhere, and
/// cheap. A counter that gets past `u32::MAX` wraps.
pub struct Stat(AtomicU32);

impl Stat {
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    pub fn add(&self, amount: u32) {
        self.0.fetch_add(amount, Ordering::Relaxed);
    }

    pub fn set(&self, value: u32) {
        self.0.store(value, Ordering::Relaxed);
    }

    pub fn get(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }
}

impl Default for Stat {
    fn default() -> Self {
        Self::new()
    }
}

/// One statistic of a [`Group`], as the service sees it.
pub struct Entry {
    pub name: &'static str,
    pub kind: Kind,
    pub stat: &'static Stat,
}

/// A group of statistics, as the service sees it. Declared with `stats_group!`.
pub struct Group {
    pub name: &'static str,
    pub stats: &'static [Entry],
}
