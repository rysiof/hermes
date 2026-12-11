//! A USB device for another machine: the loopback function on usbredir's controller, whose bus is the board's
//! second UART, for Linux's usbtest and testusb, as Zephyr's samples/subsys/usb/testusb is. It has Gadget
//! Zero's IDs, Linux's own test gadget's, as usbtest binds to those and has no new_id for others. It says
//! what's been looped, every second once it's configured.
#![no_std]
#![no_main]

use hermes::println;
use hermes::usbd::{self, Identity, Speed};

fn entry() {
    let identity = Identity {
        vendor: 0x0525,
        product: 0xa4a0,
        ..Identity::zephyr(0x0009, "Hermes testusb")
    };
    usbd::enable(identity, Speed::High).unwrap();
    println!("loopback: enabled");
    while !usbd::wait_configured(1_000) {}
    println!("usbd: configured at address {:?}", usbd::address());
    let mut said = [false; 3];
    loop {
        hermes::time::sleep(1_000);
        let counts = usbd::loopback::counts();
        println!("loopback: {:?}", counts);
        for (seen, (what, count)) in said.iter_mut().zip([
            ("bulk", counts.bulk_in.min(counts.bulk_out)),
            ("interrupt", counts.interrupt_in.min(counts.interrupt_out)),
            ("vendor", counts.vendor_in.min(counts.vendor_out)),
        ]) {
            if !*seen && count > 0 {
                *seen = true;
                println!("loopback: {} looped both ways", what);
            }
        }
    }
}

hermes::main!(entry);
