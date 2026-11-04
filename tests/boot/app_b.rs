//! One of two applications for the bootloader tests: see app_common.rs.
#![no_std]
#![no_main]

const NAME: &str = "b";
const SEED: u32 = 0x9abc_def1;

include!("app_common.rs");
