// Devices plugged in and pulled out by QEMU's monitor, `device_add` and `device_del`, while the image runs,
// and noticed by the controller's port status change events. Included by each test, which says which
// controller it's on.

use hermes::input::{EV_SYN, Event, KEY_A};
use hermes::usb::{self, ClassKind};

const WAIT_MS: u64 = 5_000;

fn monitor(command: core::fmt::Arguments) {
    hermes::test::bench("monitor", command);
}

fn next_key() -> Event {
    let keyboard = hermes::input::get("usbkbd0").unwrap();
    let deadline = hermes::time::uptime_millis() + WAIT_MS;
    while hermes::time::uptime_millis() < deadline {
        match keyboard.next_event().unwrap() {
            Some(event) if event.kind != EV_SYN => return event,
            _ => hermes::thread::sleep(1),
        }
    }
    panic!("nothing came");
}

fn count() -> usize {
    usb::rescan().unwrap()
}

hermes::ktest! {
    fn it_is_the_controller_asked_for() {
        assert_eq!(usb::controller(), Ok(CONTROLLER));
        assert_eq!(count(), 0);
    }

    fn a_keyboard_plugged_in_is_found_and_works() {
        monitor(format_args!("device_add usb-kbd,bus=xhci.0,id=plugged"));
        usb::wait_for(ClassKind::Keyboard, 0, WAIT_MS).unwrap();
        hermes::test::bench("monitor", format_args!("sendkey a 10"));
        assert_eq!(next_key(), Event::key(KEY_A, true));
        assert_eq!(next_key(), Event::key(KEY_A, false));
        monitor(format_args!("device_del plugged"));
        usb::wait_for_gone(ClassKind::Keyboard, 0, WAIT_MS).unwrap();
        assert_eq!(count(), 0);
        // Asking a keyboard that's gone isn't an error: what it said before it went, then nothing.
        let keyboard = hermes::input::get("usbkbd0").unwrap();
        assert_eq!(keyboard.next_event(), Ok(Some(Event::sync())));
        assert_eq!(keyboard.next_event(), Ok(None));
    }

    fn plugging_in_and_out_more_times_than_there_are_slots_gives_each_back() {
        for round in 0..12 {
            monitor(format_args!("device_add usb-kbd,bus=xhci.0,id=round{round}"));
            usb::wait_for(ClassKind::Keyboard, 0, WAIT_MS).unwrap();
            monitor(format_args!("device_del round{round}"));
            usb::wait_for_gone(ClassKind::Keyboard, 0, WAIT_MS).unwrap();
        }
        assert_eq!(count(), 0);
    }

    fn two_at_once_are_two() {
        monitor(format_args!("device_add usb-kbd,bus=xhci.0,id=first"));
        monitor(format_args!("device_add usb-kbd,bus=xhci.0,id=second"));
        usb::wait_for(ClassKind::Keyboard, 1, WAIT_MS).unwrap();
        monitor(format_args!("device_del first"));
        usb::wait_for_gone(ClassKind::Keyboard, 1, WAIT_MS).unwrap();
        // The one left still works.
        hermes::test::bench("monitor", format_args!("sendkey a 10"));
        assert_eq!(next_key(), Event::key(KEY_A, true));
        assert_eq!(next_key(), Event::key(KEY_A, false));
        monitor(format_args!("device_del second"));
        usb::wait_for_gone(ClassKind::Keyboard, 0, WAIT_MS).unwrap();
    }
}

hermes::ktest_main!("usb_hotplug");
