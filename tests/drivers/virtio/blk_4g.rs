//! A 4 GiB disk, whose sector numbers need FAT32, and addresses past 32 bits for its last sectors.
#![no_std]
#![no_main]

const SECTORS: u64 = 4096 * 2048;
const EXPECTED_CLAIMS: (u32, u32) = if cfg!(target_arch = "x86_64") { (0, 1) } else { (1, 0) };

include!("blk_common.rs");
