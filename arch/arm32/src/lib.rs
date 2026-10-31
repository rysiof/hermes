//! 32-bit Arm. Its profiles have little in common but the name: each is a module here, and
//! the board's platform says which it is.
#![no_std]

#[cfg(arm32_cortex_m)]
mod cortex_m;
#[cfg(arm32_cortex_m)]
pub use cortex_m::*;
