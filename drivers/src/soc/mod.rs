//! What a SoC needs done before its peripherals' own drivers can use them, such as clocks to turn on and
//! pins to give them, where it's the same for every peripheral of that SoC. See docs/DESIGN.md §7.47.

#[cfg(CONFIG_SOC_FAMILY_NORDIC_NRF)]
pub mod nrf;
#[cfg(CONFIG_SOC_FAMILY_STM32)]
pub mod stm32;
