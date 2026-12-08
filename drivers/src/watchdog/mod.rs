//! Watchdogs, as Zephyr's `watchdog` class has them: install a timeout, start it, and keep feeding
//! it, or it does what its hardware does, which is to reset the machine or to call something.
//!
//! ```ignore
//! let watchdog = hermes::watchdog::get("watchdog0").unwrap();
//! let channel = watchdog.install_timeout(Window::up_to(5000), Action::Reset)?;
//! watchdog.setup()?;
//! loop {
//!     do_some_work();
//!     watchdog.feed(channel)?;
//! }
//! ```

pub use hermes_kcore::watchdog::{WatchdogError, Window};

/// What happens if it isn't fed.
#[derive(Clone, Copy)]
pub enum Action {
    /// Resets the machine.
    Reset,
    /// Calls `function(arg)` once, and the watchdog stops. A driver may run this where nothing else
    /// can get in, as an NMI, so what's allowed in it is less than in an interrupt: see the driver.
    Callback(fn(usize), usize),
}

/// A watchdog. A device of this class has `&'static dyn Watchdog` as its `api`.
pub trait Watchdog: Sync {
    /// Chooses a timeout from the hardware's within `window`. `NotSupported` means it can't take
    /// this action, and `InvalidTimeout` that nothing it can do fits. Returns the channel to feed.
    fn install_timeout(&self, window: Window, action: Action) -> Result<usize, WatchdogError>;
    /// Starts it, with the timeout installed.
    fn setup(&self) -> Result<(), WatchdogError>;
    /// Starts the timeout over.
    fn feed(&self, channel: usize) -> Result<(), WatchdogError>;
    /// Stops it, and forgets the timeout.
    fn disable(&self) -> Result<(), WatchdogError>;
    /// True if the hardware says that it, in particular, caused the reset that started this boot.
    /// Most can't tell, and `hermes::boot::reason()` can only say `Unexplained`.
    fn caused_reset(&self) -> bool {
        false
    }
}

#[cfg(CONFIG_WATCHDOG_CMSDK)]
pub mod cmsdk;
#[cfg(CONFIG_WATCHDOG_I6300ESB)]
pub mod i6300esb;
#[cfg(CONFIG_WDT_SIFIVE)]
pub mod sifive;
#[cfg(CONFIG_WATCHDOG_SIM)]
pub mod sim;
#[cfg(CONFIG_WATCHDOG_TCO)]
pub mod tco;
