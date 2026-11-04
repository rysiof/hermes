//! Hot-plugging on QEMU's `nec-usb-xhci`, NEC's uPD720200, whose interrupt on q35 is an MSI rather than
//! qemu-xhci's MSI-X.
#![no_std]
#![no_main]

const CONTROLLER: &str = "nec-usb-xhci";

include!("hotplug_common.rs");
