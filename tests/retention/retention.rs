//! Retention areas and the boot mode across real resets: one the image asks for, and one from outside,
//! as a reset button or a debugger would give, by QEMU's `system_reset` from its monitor, which the image
//! doesn't see coming. QEMU's log of CPU resets, which the runner counts, says both happened.
//!
//! external.rs has only the second, for boards that have no way to reset themselves.
#![no_std]
#![no_main]

const EXTERNAL_ONLY: bool = false;

include!("body.rs");
