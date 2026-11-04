//! QEMU's `usb-kbd` told `usb_version=1`, a full speed device: its interrupt endpoint's interval in frames,
//! and EP0's packets 8 bytes until its descriptor's been read.
#![no_std]
#![no_main]

const SPEED: hermes::usb::Speed = hermes::usb::Speed::Full;

include!("keyboard_common.rs");
