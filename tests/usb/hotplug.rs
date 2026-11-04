//! Hot-plugging on QEMU's `qemu-xhci`.
#![no_std]
#![no_main]

const CONTROLLER: &str = "qemu-xhci";

include!("hotplug_common.rs");
