//! 32-bit Arm. Its profiles have little in common but the name: each is a module here, and
//! the board's platform says which it is.
#![no_std]

#[cfg(all(arm32_cortex_m, not(arm32_v6m)))]
mod cortex_m;
#[cfg(all(arm32_cortex_m, not(arm32_v6m)))]
pub use cortex_m::*;
#[cfg(arm32_v6m)]
mod cortex_m_v6;
#[cfg(arm32_v6m)]
pub use cortex_m_v6::*;
