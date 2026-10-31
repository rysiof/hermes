//! The machine starts this at EL1.
#![no_std]
#![no_main]

const EXPECTED: u8 = 1;
include!("boot_el.rs");
