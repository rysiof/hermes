//! 32-bit Arm. Its profiles have little in common but the name: each is a module here, and
//! the board's platform says which it is.
#![no_std]

// Kconfig's FPU says what the Rust target does, which Kconfig can't choose: they have to agree.
#[cfg(all(target_abi = "eabihf", not(CONFIG_FPU)))]
compile_error!("the Rust target passes floats in FP registers (eabihf): the board's defconfig needs CONFIG_FPU=y");
#[cfg(all(not(target_abi = "eabihf"), CONFIG_FPU))]
compile_error!("CONFIG_FPU=y, but the Rust target is soft-float: an eabihf target is what keeps FP registers");

#[cfg(all(arm32_cortex_m, not(arm32_v6m), CONFIG_CPU_HAS_DCACHE))]
mod cache_m;
#[cfg(all(arm32_cortex_m, not(arm32_v6m)))]
mod cortex_m;
#[cfg(all(arm32_cortex_m, not(arm32_v6m)))]
pub use cortex_m::*;
#[cfg(arm32_v6m)]
mod cortex_m_v6;
#[cfg(arm32_v6m)]
pub use cortex_m_v6::*;

#[cfg(any(arm32_cortex_a, arm32_cortex_r))]
mod cache_ar;
#[cfg(arm32_cortex_a)]
mod cortex_a;
#[cfg(arm32_cortex_a)]
use cortex_a as machine;
#[cfg(any(arm32_cortex_a, arm32_cortex_r))]
mod cortex_ar;
#[cfg(arm32_cortex_r)]
mod cortex_r;
#[cfg(any(arm32_cortex_a, arm32_cortex_r))]
pub use cortex_ar::*;
#[cfg(arm32_cortex_r)]
use cortex_r as machine;
