//! A 64 MiB disk, on the board's usual transport.
#![no_std]
#![no_main]

const SECTORS: u64 = 64 * 2048;
const EXPECTED_CLAIMS: (u32, u32) = if cfg!(target_arch = "x86_64") { (0, 1) } else { (1, 0) };

include!("blk_common.rs");
