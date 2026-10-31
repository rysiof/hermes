//! A virtio random number device, on PCI.
#![no_std]
#![no_main]

const EXPECTED_CLAIMS: (u32, u32) = (0, 1);

include!("rng_common.rs");
