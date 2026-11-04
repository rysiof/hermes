//! QEMU's `usb-kbd` on its `qemu-xhci`, which is a high speed device unless told otherwise.
#![no_std]
#![no_main]

const SPEED: hermes::usb::Speed = hermes::usb::Speed::High;

include!("keyboard_common.rs");
