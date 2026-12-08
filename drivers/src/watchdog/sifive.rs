//! SiFive's watchdog in the always-on block, `sifive,wdt`, as Zephyr's `wdt_sifive`; what it's told is
//! `hermes_kcore::watchdog::sifive`'s. A reset, or nothing: its interrupt is the same timeout, and Zephyr's calls
//! nothing either, so a callback isn't supported. It can't tell a reset was its own, as QEMU's reset clears WDOGCFG.

use super::{Action, Watchdog, WatchdogError, Window};
use crate::bus::{IrqCell, Mmio};
use hermes_kcore::watchdog::sifive::SifiveWdt;

pub struct Sifive {
    inner: IrqCell<SifiveWdt<Mmio>>,
}

impl Sifive {
    pub const fn new(address: usize, hz: u32) -> Self {
        Self {
            inner: IrqCell::new(SifiveWdt::new(Mmio(address), hz as u64)),
        }
    }

    pub fn init(&self) {
        self.inner.with(SifiveWdt::init);
    }
}

impl Watchdog for Sifive {
    fn install_timeout(&self, window: Window, action: Action) -> Result<usize, WatchdogError> {
        self.inner
            .with(|wdt| wdt.install(window, matches!(action, Action::Reset)))
    }

    fn setup(&self) -> Result<(), WatchdogError> {
        self.inner.with(SifiveWdt::setup)
    }

    fn feed(&self, channel: usize) -> Result<(), WatchdogError> {
        self.inner.with(|wdt| wdt.feed(channel))
    }

    fn disable(&self) -> Result<(), WatchdogError> {
        self.inner.with(SifiveWdt::disable)
    }
}

macro_rules! define_sifive_wdt {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static WATCHDOG: Sifive = Sifive::new(node::REG_ADDR, node::CLOCK_FREQUENCY);
            static API: &'static dyn Watchdog = &WATCHDOG;

            fn init(_device: &'static Device) -> Result<(), i32> {
                // Only if asked, as Zephyr: a watchdog a bootloader started is otherwise left running.
                if cfg!(CONFIG_WDT_DISABLE_AT_BOOT) {
                    WATCHDOG.init();
                }
                Ok(())
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_sifive_wdt!(define_sifive_wdt);
