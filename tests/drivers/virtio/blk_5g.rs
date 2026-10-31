//! A 5 GiB disk, which needs FAT32, and whose last sectors are past 32 bits counted in bytes.
#![no_std]
#![no_main]

const SECTORS: u64 = 5120 * 2048;
const EXPECTED_CLAIMS: (u32, u32) = if cfg!(target_arch = "x86_64") { (0, 1) } else { (1, 0) };

include!("blk_common.rs");
