//! QEMU's `usb-hub`, a full speed hub with eight ports, on root port 1, with a keyboard on its port 1 and a
//! USB stick holding a FAT filesystem on its port 2: devices addressed by route string through it, and a
//! keyboard plugged into it and pulled out while the image runs.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::fs;
use hermes::input::{EV_SYN, Event, KEY_A};
use hermes::usb::{self, Class, ClassKind, Speed};

const WAIT_MS: u64 = 10_000;

fn ready() {
    usb::wait_for(ClassKind::Keyboard, 0, WAIT_MS).unwrap();
    usb::wait_for(ClassKind::MassStorage, 0, WAIT_MS).unwrap();
}

fn next_key(nth: usize) -> Event {
    let keyboard = usb::keyboard(nth).unwrap();
    let deadline = hermes::time::uptime_millis() + 5_000;
    while hermes::time::uptime_millis() < deadline {
        match keyboard.next_event().unwrap() {
            Some(event) if event.kind != EV_SYN => return event,
            _ => hermes::thread::sleep(1),
        }
    }
    panic!("nothing came");
}

hermes::ktest! {
    fn what_is_behind_the_hub_is_found_by_its_route() {
        ready();
        let (mut hubs, mut keyboards, mut disks) = (0, 0, 0);
        usb::for_each_device(|device| match device.class {
            Class::Hub { .. } => {
                hubs += 1;
                assert_eq!(device.route, 0);
                assert!(device.driven);
            }
            Class::Keyboard { .. } => {
                keyboards += 1;
                assert_eq!(device.route, 0x1);
                // A full speed hub has nothing faster behind it.
                assert_eq!(device.speed, Speed::Full);
            }
            Class::MassStorage { .. } => {
                disks += 1;
                assert_eq!(device.route, 0x2);
                assert_eq!(device.speed, Speed::Full);
                assert!(device.driven);
            }
            _ => panic!("what's this?"),
        })
        .unwrap();
        assert_eq!((hubs, keyboards, disks), (1, 1, 1));
    }

    fn keys_come_through_the_hub() {
        ready();
        hermes::test::bench("monitor", format_args!("sendkey a 10"));
        assert_eq!(next_key(0), Event::key(KEY_A, true));
        assert_eq!(next_key(0), Event::key(KEY_A, false));
    }

    fn a_file_comes_through_the_hub() {
        ready();
        fs::mount("usb", usb::disk(0).unwrap()).unwrap();
        assert_eq!(fs::read("/usb/FROMHOST.TXT").unwrap(), b"from the host\n");
        fs::write("/usb/HUB.TXT", b"written through a hub\n").unwrap();
        drop(fs::unmount("usb").unwrap());
    }

    fn a_keyboard_plugged_into_the_hub_is_found_and_goes() {
        ready();
        hermes::test::bench("monitor", format_args!("device_add usb-kbd,bus=xhci.0,port=1.3,id=late"));
        usb::wait_for(ClassKind::Keyboard, 1, WAIT_MS).unwrap();
        let mut routes = 0;
        usb::for_each_device(|device| {
            if device.route == 0x3 {
                routes += 1;
            }
        })
        .unwrap();
        assert_eq!(routes, 1);
        hermes::test::bench("monitor", format_args!("device_del late"));
        usb::wait_for_gone(ClassKind::Keyboard, 1, WAIT_MS).unwrap();
        // The one that was there all along still works.
        hermes::test::bench("monitor", format_args!("sendkey a 10"));
        assert_eq!(next_key(0), Event::key(KEY_A, true));
        assert_eq!(next_key(0), Event::key(KEY_A, false));
    }
}

hermes::ktest_main!("usb_hub");
