//! A USB keyboard for a Linux machine, on usbredir's controller: it types as `hid_device.rs` does, but in whichever
//! protocol the host left it, which for Linux is the report protocol, and says what the host does with its LEDs.
#![no_std]
#![no_main]

use hermes::println;
use hermes::usbd::{self, Identity, Speed, hid};

/// HID's usages for h, e, r, m, e and s.
const WORD: [u8; 6] = [0x0b, 0x08, 0x15, 0x10, 0x08, 0x16];
const LEFT_SHIFT: u8 = 0x02;
const A: u8 = 0x04;
const CAPS_LOCK: u8 = 0x02;

fn press(modifiers: u8, usage: Option<u8>) {
    while !hid::submit(hid::keys(modifiers, usage), 1_000) {}
}

fn entry() {
    usbd::enable(Identity::zephyr(0x0002, "Hermes keyboard"), Speed::High).unwrap();
    while !usbd::wait_configured(1_000) {}
    println!("usbd: configured");
    let (mut leds, mut protocol) = (0, None);
    loop {
        // SeaBIOS may have it first, in the boot protocol, and Linux's reset puts it back.
        if protocol != Some(hid::protocol()) {
            protocol = Some(hid::protocol());
            let report = protocol == Some(hid::REPORT_PROTOCOL);
            println!("usbd: in the {} protocol", if report { "report" } else { "boot" });
        }
        for usage in WORD {
            press(0, Some(usage));
            press(0, None);
        }
        press(LEFT_SHIFT, None);
        press(LEFT_SHIFT, Some(A));
        press(LEFT_SHIFT, None);
        press(0, None);
        for _ in 0..50 {
            let now = hid::leds();
            if (now ^ leds) & CAPS_LOCK != 0 {
                println!("usbd: Caps Lock {}", if now & CAPS_LOCK != 0 { "lit" } else { "out" });
            }
            leds = now;
            hermes::thread::sleep(10);
        }
    }
}

hermes::main!(entry);
