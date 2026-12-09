//! Clocks, counters, watchdogs and machine identity: their drivers are in `hermes_drivers`, below the
//! kernel, so this is what gets them their interrupts, and finds them by name.
//!
//! A driver can't connect its own interrupt, for the same reason it can't use anything else that's
//! in the kernel. So each that has one offers `on_interrupt` for each node, and it's connected here.

macro_rules! connect_interrupts {
    ($config:meta, $foreach:ident, $($driver:ident)::+) => {
        #[cfg($config)]
        const _: () = {
            // Unused where the only nodes of the kind are the kernel's own, which an `unchosen` list leaves out.
            #[allow(unused_macros)]
            macro_rules! connect {
                ($node:ident) => {
                    $crate::irq_connect!(hermes_dt::nodes::$node, hermes_drivers::$($driver)::+::$node::on_interrupt);
                };
            }
            hermes_dt::$foreach!(connect);
        };
    };
}

connect_interrupts!(CONFIG_RTC_PL031, dt_foreach_okay_arm_pl031, rtc::pl031);
connect_interrupts!(CONFIG_RTC_GOLDFISH, dt_foreach_okay_google_goldfish_rtc, rtc::goldfish);
connect_interrupts!(CONFIG_RTC_MC146818, dt_foreach_okay_motorola_mc146818, rtc::mc146818);
connect_interrupts!(CONFIG_RTC_SIM, dt_foreach_okay_zephyr_rtc_emul, rtc::sim);
connect_interrupts!(
    CONFIG_COUNTER_CMSDK_TIMER,
    dt_foreach_okay_arm_cmsdk_timer,
    counter::cmsdk_timer
);
connect_interrupts!(
    CONFIG_COUNTER_CMSDK_DUALTIMER,
    dt_foreach_okay_arm_cmsdk_dtimer,
    counter::cmsdk_dualtimer
);
connect_interrupts!(CONFIG_COUNTER_HPET, dt_foreach_okay_intel_hpet, counter::hpet);
connect_interrupts!(CONFIG_COUNTER_I8254, dt_foreach_okay_intel_i8254, counter::i8254);
connect_interrupts!(
    CONFIG_COUNTER_NRF_TIMER,
    dt_foreach_okay_unchosen_nordic_nrf_timer,
    counter::nrf_timer
);
connect_interrupts!(
    CONFIG_COUNTER_SIM,
    dt_foreach_okay_zephyr_native_sim_counter,
    counter::sim
);
connect_interrupts!(CONFIG_WATCHDOG_SIM, dt_foreach_okay_hermes_sim_watchdog, watchdog::sim);

/// Real-time clocks.
pub mod rtc {
    pub use hermes_drivers::rtc::{DateTime, Rtc, RtcError};
    pub use hermes_kcore::calendar::{is_leap_year, seconds_until};

    /// The clock with this label, if it's there and started.
    pub fn get(name: &str) -> Option<&'static dyn Rtc> {
        crate::device::get(name)
            .filter(|device| device.is_ready())?
            .api::<&'static dyn Rtc>()
            .copied()
    }

    /// The time by the board's clock, the one labelled `rtc0`, if it has one and it knows.
    pub fn system_time() -> Option<DateTime> {
        get("rtc0")?.get_time().ok()
    }
}

/// Hardware counters.
pub mod counter {
    pub use hermes_drivers::counter::{Callback, Counter, CounterError};

    /// The counter with this label, if it's there and started.
    pub fn get(name: &str) -> Option<&'static dyn Counter> {
        crate::device::get(name)
            .filter(|device| device.is_ready())?
            .api::<&'static dyn Counter>()
            .copied()
    }
}

/// Watchdogs.
pub mod watchdog {
    pub use hermes_drivers::watchdog::{Action, Watchdog, WatchdogError, Window};

    /// The watchdog with this label, if it's there and started. `watchdog0` is the board's own.
    pub fn get(name: &str) -> Option<&'static dyn Watchdog> {
        crate::device::get(name)
            .filter(|device| device.is_ready())?
            .api::<&'static dyn Watchdog>()
            .copied()
    }
}

/// Telling this machine from others, and why it last reset.
pub mod hwinfo {
    use crate::boot::{self, BootReason};
    pub use hermes_drivers::hwinfo::{HwInfo, HwInfoError};

    /// Why this boot happened, as Zephyr's `hwinfo_get_reset_cause` says it. Of the hardware here
    /// only some watchdogs can say anything about it. Otherwise it's `hermes::boot::reason()`.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum ResetCause {
        /// The power came on, or memory is as if it had.
        PowerOn,
        /// `sys_reboot`.
        Software,
        /// A watchdog that knows it did it.
        Watchdog,
        /// A reset that nothing asked for: a button, a debugger, or a watchdog that can't tell.
        Unknown,
    }

    /// Why this boot happened.
    pub fn reset_cause() -> ResetCause {
        let watchdog_says = crate::device::all()
            .filter(|device| device.is_ready())
            .filter_map(|device| device.api::<&'static dyn crate::watchdog::Watchdog>())
            .any(|watchdog| watchdog.caused_reset());
        if watchdog_says {
            return ResetCause::Watchdog;
        }
        match boot::reason() {
            BootReason::PowerOn | BootReason::Damaged => ResetCause::PowerOn,
            BootReason::SoftwareWarm | BootReason::SoftwareCold => ResetCause::Software,
            BootReason::Unexplained => ResetCause::Unknown,
        }
    }

    /// Copies out as much of an ID for this machine as fits, and returns how many bytes that was.
    /// It's for telling machines apart, as far as the board can: `qemu_cortex_m3`'s only says
    /// what kind of machine it is, and on other QEMU boards, it's the command line's `-uuid`.
    pub fn device_id(out: &mut [u8]) -> Result<usize, HwInfoError> {
        crate::device::get("hwinfo0")
            .filter(|device| device.is_ready())
            .and_then(|device| device.api::<&'static dyn HwInfo>())
            .ok_or(HwInfoError::NotSupported)?
            .device_id(out)
    }
}
