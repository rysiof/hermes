//! A sequence of tones on virtio's sound device on the MMIO transport, recorded by QEMU and checked by the runner.
#![no_std]
#![no_main]

const ON_PCI: bool = false;

include!("virtio_common.rs");
include!("tones_cases.rs");
