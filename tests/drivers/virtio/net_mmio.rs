//! Virtio network interfaces, on the MMIO transport.
#![no_std]
#![no_main]

const EXPECTED_CLAIMS: (u32, u32) = (2, 0);

include!("net_common.rs");
