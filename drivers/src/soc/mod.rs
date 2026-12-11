//! What a SoC needs done before its peripherals' own drivers can use them, such as clocks to turn on and
//! pins to give them, where it's the same for every peripheral of that SoC. See docs/DESIGN.md §7.47.

#[cfg(CONFIG_SOC_FAMILY_MAX32)]
pub mod max32;
#[cfg(CONFIG_SOC_FAMILY_NORDIC_NRF)]
pub mod nrf;
#[cfg(CONFIG_SOC_TI_LM3S6965)]
pub mod stellaris;
#[cfg(CONFIG_SOC_FAMILY_STM32)]
pub mod stm32;

/// What the SoC needs done before anything else, as Zephyr's `soc_early_init_hook`: the system clock moved off
/// reset's, where the devicetree says so. The kernel calls it first, before the console starts.
pub fn early_init() {
    #[cfg(CONFIG_SOC_FAMILY_STM32)]
    stm32::early_init();
}
