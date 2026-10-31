//! Virtio network interfaces, on PCI.
#![no_std]
#![no_main]

const EXPECTED_CLAIMS: (u32, u32) = (0, 2);

include!("net_common.rs");
