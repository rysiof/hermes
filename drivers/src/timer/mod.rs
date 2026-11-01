//! System timers, reached through static dispatch. Time is in kernel ticks.

/// The kernel's time source.
pub trait Timer {
    /// The interrupt line the timer fires on.
    const LINE: u32;

    /// Starts counting. Interrupts arrive once the line is enabled.
    fn init();
    /// Ticks since `init`.
    fn now() -> u64;
    /// Requests an interrupt at or soon after `tick`. Periodic timers ignore this
    /// and fire every tick; if `tick` has passed, the interrupt must still happen.
    fn set_alarm(tick: u64);
    /// Called from the timer's interrupt handler, before `now`.
    fn on_interrupt();
}

/// Ticks per second, from Kconfig.
pub const TICK_HZ: u64 = hermes_config::SYS_CLOCK_TICKS_PER_SEC as u64;

#[cfg(CONFIG_TIMER_ARM_GENERIC)]
pub mod arm_generic;
#[cfg(CONFIG_TIMER_CLINT)]
pub mod clint;
#[cfg(CONFIG_TIMER_CORTEX_A9_GLOBAL)]
pub mod cortex_a9_global;
#[cfg(CONFIG_LAPIC)]
pub mod lapic;
#[cfg(CONFIG_TIMER_GPTIMER)]
pub mod gptimer;
#[cfg(CONFIG_TIMER_MIPS_CP0)]
pub mod mips_cp0;
#[cfg(CONFIG_TIMER_NRF)]
pub mod nrf_timer;
#[cfg(CONFIG_SIM_DEVICES)]
pub mod sim;
#[cfg(CONFIG_TIMER_XTENSA_CCOUNT)]
pub mod xtensa_ccount;
#[cfg(CONFIG_TIMER_SYSTICK)]
pub mod systick;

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
