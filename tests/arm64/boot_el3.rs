//! The machine starts this at EL3.
#![no_std]
#![no_main]

const EXPECTED: u8 = 3;
include!("boot_el.rs");
