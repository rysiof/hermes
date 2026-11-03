//! A sequence of tones on virtio's sound device on PCI, by INTx, recorded by QEMU and checked by the runner.
#![no_std]
#![no_main]

const ON_PCI: bool = true;

include!("virtio_common.rs");
include!("tones_cases.rs");
