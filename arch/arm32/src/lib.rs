//! 32-bit Arm. Its profiles have little in common but the name: each is a module here, and
//! the board's platform says which it is.
#![no_std]

#[cfg(arm32_cortex_m)]
mod cortex_m;
#[cfg(arm32_cortex_m)]
pub use cortex_m::*;

#[cfg(arm32_cortex_a)]
mod cortex_a;
#[cfg(arm32_cortex_a)]
use cortex_a as machine;
#[cfg(any(arm32_cortex_a, arm32_cortex_r))]
mod cortex_ar;
#[cfg(arm32_cortex_r)]
mod cortex_r;
#[cfg(arm32_cortex_r)]
use cortex_r as machine;
#[cfg(any(arm32_cortex_a, arm32_cortex_r))]
pub use cortex_ar::*;
