//! A virtio random number device, on the MMIO transport.
#![no_std]
#![no_main]

const EXPECTED_CLAIMS: (u32, u32) = (1, 0);

include!("rng_common.rs");
