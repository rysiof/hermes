//! Retention areas and the boot mode across a reset from outside, by QEMU's `system_reset`, on boards
//! that have no way to reset themselves. See retention.rs.
#![no_std]
#![no_main]

const EXTERNAL_ONLY: bool = true;

include!("body.rs");
