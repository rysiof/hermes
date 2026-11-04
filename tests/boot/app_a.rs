//! One of two applications for the bootloader tests: see app_common.rs.
#![no_std]
#![no_main]

const NAME: &str = "a";
const SEED: u32 = 0x1234_5678;

include!("app_common.rs");
