//! TrustZone-M: what the Secure and the Non-secure image share, and each one's own half.
//!
//! The two images are built and linked apart, so what they agree on is here: where each entry point
//! is in the Secure image's table of veneers, and what its answers mean. The Secure half programs
//! the SAU, sets up Non-secure state and jumps to it, and makes sense of a fault that came from
//! there. The Non-secure half calls a veneer. The SoC's own controllers, the MPCs and PPCs, belong
//! to the Secure image of the board that has them. See `docs/DESIGN.md` §7.40.
#![no_std]

#[cfg(CONFIG_ARM_TRUSTZONE_M)]
pub mod abi;
#[cfg(CONFIG_ARM_TRUSTZONE_M)]
pub mod cmse;
#[cfg(CONFIG_TRUSTED_EXECUTION_NONSECURE)]
pub mod nonsecure;
#[cfg(CONFIG_TRUSTED_EXECUTION_SECURE)]
pub mod secure;
