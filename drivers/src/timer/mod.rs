//! System timers, reached through static dispatch. Time is in kernel ticks, and in the counts of the
//! timer's own counter, which every one of them has, so that time finer than a tick can be told.
//!
//! Every one is tickless: it interrupts when asked, and otherwise only as often as its counter's width
//! needs it to, to keep count. See section 7.31 of the design.

use hermes_kcore::clock::{scale_down, scale_up};

/// The kernel's time source.
pub trait Timer {
    /// The interrupt line the timer fires on.
    const LINE: u32;

    /// Starts counting. Interrupts arrive once the line is enabled.
    fn init();
    /// Ticks since `init`, or since the counter started, which is the same for every caller.
    fn now() -> u64;
    /// Requests an interrupt at or soon after `tick`. If `tick` has passed, the interrupt must
    /// still happen. One may come sooner, and the kernel asks again, as it does after every one.
    fn set_alarm(tick: u64);
    /// Called from the timer's interrupt handler, before `now`.
    fn on_interrupt();
    /// The counter `now` is counted from, in its own counts, which [`Timer::frequency`] says how fast
    /// go. Never goes back.
    fn cycles() -> u64;
    /// The counter's counts per second.
    fn frequency() -> u64;
}

/// Ticks per second, from Kconfig.
pub const TICK_HZ: u64 = hermes_config::SYS_CLOCK_TICKS_PER_SEC as u64;

/// The tick a count of a counter at `frequency` is in.
pub const fn cycles_to_ticks(cycles: u64, frequency: u64) -> u64 {
    scale_down(cycles, frequency, TICK_HZ)
}

/// The first count of a counter at `frequency` that's in `tick`, so that an alarm set by it is
/// never early.
pub const fn ticks_to_cycles(tick: u64, frequency: u64) -> u64 {
    scale_up(tick, TICK_HZ, frequency)
}

#[cfg(CONFIG_TIMER_ARM_GENERIC)]
pub mod arm_generic;
#[cfg(CONFIG_TIMER_CLINT)]
pub mod clint;
#[cfg(CONFIG_TIMER_CORTEX_A9_GLOBAL)]
pub mod cortex_a9_global;
#[cfg(CONFIG_TIMER_GPTIMER)]
pub mod gptimer;
#[cfg(CONFIG_LAPIC)]
pub mod lapic;
#[cfg(CONFIG_TIMER_MIPS_CP0)]
pub mod mips_cp0;
#[cfg(CONFIG_NRF_RTC_TIMER)]
pub mod nrf_rtc;
#[cfg(CONFIG_TIMER_NRF)]
pub mod nrf_timer;
#[cfg(CONFIG_SIM_DEVICES)]
pub mod sim;
#[cfg(CONFIG_TIMER_SYSTICK)]
pub mod systick;
#[cfg(CONFIG_TIMER_XTENSA_CCOUNT)]
pub mod xtensa_ccount;

macro_rules! timer_type {
    (riscv_clint0, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = clint::Clint;
    };
    (mti_cp0_timer, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = mips_cp0::MipsCp0Timer;
    };
    (gaisler_gptimer, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = gptimer::Gptimer;
    };
    (cdns_xtensa_ccount_timer, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = xtensa_ccount::XtensaCcountTimer;
    };
    (arm_armv8_timer, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = arm_generic::ArmGeneric;
    };
    (arm_cortex_a9_global_timer, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = cortex_a9_global::GlobalTimer;
    };
    (arm_armv7m_systick, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = systick::SysTick;
    };
    (nordic_nrf_timer, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = nrf_timer::NrfTimer;
    };
    (nordic_nrf_rtc, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = nrf_rtc::NrfRtc;
    };
    (intel_lapic_timer, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = lapic::Lapic;
    };
    (hermes_sim_timer, $node:ident) => {
        /// The timer named by `chosen { hermes,timer }`.
        pub type SysTimer = sim::SimTimer;
    };
}
hermes_dt::dt_chosen_timer!(timer_type);
