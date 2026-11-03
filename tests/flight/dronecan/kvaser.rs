//! DroneCAN between two nodes, each on one of two of QEMU's `kvaser_pci`, an SJA1000 each, on one of its CAN
//! buses: so every frame goes through QEMU's model of a controller twice and its bus once. Both nodes are still
//! this image's, so the protocol only meets itself.
#![no_std]
#![no_main]

use hermes::can::{self, Mode as CanMode};
use hermes_drivers::can::CanRef;

fn controllers() -> (CanRef, CanRef) {
    (
        can::get("can0").expect("the machine has this one"),
        can::get("can1").expect("the machine has this one"),
    )
}

fn start_controllers() {
    let (a, b) = controllers();
    for can in [a, b] {
        can.set_mode(CanMode::Normal).unwrap();
        can.set_bitrate(1_000_000).unwrap();
    }
    b.start().unwrap();
    a.start().unwrap();
}

include!("common.rs");

hermes::ktest_main!("dronecan_kvaser");
