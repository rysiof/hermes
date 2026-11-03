//! Latency, the shortest period that keeps up, and capture, on virtio's sound device on PCI.
#![no_std]
#![no_main]

const ON_PCI: bool = true;

include!("virtio_common.rs");
include!("latency_cases.rs");

hermes::ktest_main!("audio_virtio_latency");
