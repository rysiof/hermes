//! The machine starts this at EL2.
#![no_std]
#![no_main]

const EXPECTED: u8 = 2;
include!("boot_el.rs");
