//! A Hermes keyboard in another machine, `tests/usbd:hid_device`, plugged into this machine's `qemu-xhci`
//! by QEMU's `usb-redir`: the host stack of §7.44 finds it, puts it in the boot protocol, and reads what it
//! types from its interrupt endpoint, as input events.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use hermes::input::{self, EV_KEY, Event};
use hermes::usb::{self, Class, ClassKind, Speed};

const KEY_LEFTSHIFT: u16 = 42;
/// Linux's codes for h, e, r, m, e, s and a.
const KEY_H: u16 = 35;
const KEY_E: u16 = 18;
const KEY_R: u16 = 19;
const KEY_M: u16 = 50;
const KEY_S: u16 = 31;
const KEY_A: u16 = 30;

fn next() -> Option<Event> {
    let deadline = hermes::time::uptime_millis() + 10_000;
    while hermes::time::uptime_millis() < deadline {
        if let Some(event) = input::get("usbkbd0")?.next_event().unwrap() {
            return Some(event);
        }
        hermes::thread::sleep(1);
    }
    None
}

hermes::ktest! {
    fn it_is_found_as_a_boot_keyboard_at_high_speed() {
        usb::wait_for(ClassKind::Keyboard, 0, 30_000).unwrap();
        let mut found = 0;
        usb::for_each_device(|device| {
            found += 1;
            assert!(matches!(device.class, Class::Keyboard { max_packet: 8, .. }), "{:?}", device.class);
            assert_eq!((device.info.device.vendor, device.info.device.product), (0x2fe3, 0x0002));
            assert_eq!(device.info.product.as_str(), "Hermes keyboard");
            assert_eq!(device.speed, Speed::High);
            assert!(device.driven);
            // 10 ms at high speed is 64 microframes, 2^6, which bInterval says as 7.
            assert_eq!(device.info.configuration.interfaces()[0].endpoints()[0].interval, 7);
        })
        .unwrap();
        assert_eq!(found, 1);
    }

    fn what_it_types_comes_as_presses_and_releases() {
        usb::wait_for(ClassKind::Keyboard, 0, 30_000).unwrap();
        let mut expected = Vec::new();
        for key in [KEY_H, KEY_E, KEY_R, KEY_M, KEY_E, KEY_S] {
            expected.push((key, 1));
            expected.push((key, 0));
        }
        expected.extend([(KEY_LEFTSHIFT, 1), (KEY_A, 1), (KEY_A, 0), (KEY_LEFTSHIFT, 0)]);
        // The device types it over and over: one whole round of it, from its first press.
        let mut keys = Vec::new();
        while !keys.windows(expected.len()).any(|window| window == expected.as_slice()) {
            let Some(event) = next() else { break };
            if event.kind == EV_KEY {
                keys.push((event.code, event.value));
            }
        }
        assert!(
            keys.windows(expected.len()).any(|window| window == expected.as_slice()),
            "never a whole round: {keys:?}"
        );
    }
}

hermes::ktest_main!("usbd_redir_hid");
