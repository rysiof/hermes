//! A USB keyboard for another machine, on usbredir's controller: whenever the host has it configured in the
//! boot protocol, it types `hermes`, then a capital A with the left shift held, every half a second. On q35
//! the PC's firmware finds the keyboard first and reads what it types until the kernel resets the
//! controller, so the host test looks for one whole round.
#![no_std]
#![no_main]

use hermes::println;
use hermes::usbd::{self, Identity, Speed, hid};

/// HID's usages for h, e, r, m, e and s.
const WORD: [u8; 6] = [0x0b, 0x08, 0x15, 0x10, 0x08, 0x16];
const LEFT_SHIFT: u8 = 0x02;
const A: u8 = 0x04;

fn press(modifiers: u8, usage: Option<u8>) {
    while !hid::submit(hid::keys(modifiers, usage), 1_000) {}
}

fn entry() {
    usbd::enable(Identity::zephyr(0x0002, "Hermes keyboard"), Speed::High).unwrap();
    println!("usbd: enabled");
    loop {
        while !(usbd::is_configured() && hid::protocol() == hid::BOOT_PROTOCOL) {
            hermes::thread::sleep(10);
        }
        println!("usbd: boot protocol");
        for usage in WORD {
            press(0, Some(usage));
            press(0, None);
        }
        press(LEFT_SHIFT, None);
        press(LEFT_SHIFT, Some(A));
        press(LEFT_SHIFT, None);
        press(0, None);
        if hid::flush(1_000) {
            println!("usbd: typed");
        }
        hermes::thread::sleep(500);
    }
}

hermes::main!(entry);
