//! DroneCAN between two nodes on Zephyr's loopback CAN controller, on every board. Both are in this image, so
//! this only shows the node agreeing with itself, and its blocking and timing on each CPU.
#![no_std]
#![no_main]

use hermes::can::{self, Mode as CanMode};
use hermes_drivers::can::CanRef;

fn controllers() -> (CanRef, CanRef) {
    let both = can::get("loopback0").expect("the overlay has it");
    (both, both)
}

fn start_controllers() {
    let (can, _) = controllers();
    can.set_mode(CanMode::Loopback).unwrap();
    can.set_bitrate(1_000_000).unwrap();
    can.start().unwrap();
}

include!("common.rs");

hermes::ktest_main!("dronecan_loopback");
