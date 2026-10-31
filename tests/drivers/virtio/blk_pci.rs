//! A disk on PCI, on the boards that would use MMIO by choice.
#![no_std]
#![no_main]

const SECTORS: u64 = 64 * 2048;
const EXPECTED_CLAIMS: (u32, u32) = (0, 1);

include!("blk_common.rs");
