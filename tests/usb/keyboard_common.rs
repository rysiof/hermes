// A keyboard on the controller, with keys pressed from QEMU's monitor as a person at its console would, and
// reported by its boot protocol on its interrupt endpoint. Included by each test, which says how fast it is.

use hermes::input::{self, EV_SYN, Event, KEY_A, KEY_B};
use hermes::usb::{self, Class, ClassKind};
use hermes_drivers::input::InputRef;

const KEY_LEFTSHIFT: u16 = 42;
const KEY_ENTER: u16 = 28;
const WAIT_MS: u64 = 5_000;

fn keyboard() -> InputRef {
    usb::wait_for(ClassKind::Keyboard, 0, 10_000).unwrap();
    input::get("usbkbd0").expect("it should be there")
}

fn next() -> Event {
    let deadline = hermes::time::uptime_millis() + WAIT_MS;
    while hermes::time::uptime_millis() < deadline {
        if let Some(event) = keyboard().next_event().unwrap() {
            return event;
        }
        hermes::thread::sleep(1);
    }
    panic!("nothing came");
}

fn press(key: &str) {
    hermes::test::bench("monitor", format_args!("sendkey {} 10", key));
}

fn next_key() -> Event {
    loop {
        let event = next();
        if event.kind != EV_SYN {
            return event;
        }
    }
}

hermes::ktest! {
    fn it_is_found_as_a_keyboard() {
        keyboard();
        let mut keyboards = 0;
        usb::for_each_device(|device| {
            if let Class::Keyboard { .. } = device.class {
                keyboards += 1;
                assert_eq!(device.info.product.as_str(), "QEMU USB Keyboard");
                assert_eq!(device.speed, SPEED);
                assert!(device.driven);
            }
        })
        .unwrap();
        assert_eq!(keyboards, 1);
    }

    fn a_press_and_a_release_come_each_with_its_end_of_report() {
        keyboard();
        press("a");
        assert_eq!(next(), Event::key(KEY_A, true));
        assert_eq!(next(), Event::sync());
        assert_eq!(next(), Event::key(KEY_A, false));
        assert_eq!(next(), Event::sync());
    }

    fn different_keys_are_different() {
        keyboard();
        press("b");
        assert_eq!(next_key(), Event::key(KEY_B, true));
        assert_eq!(next_key(), Event::key(KEY_B, false));
        press("ret");
        assert_eq!(next_key(), Event::key(KEY_ENTER, true));
        assert_eq!(next_key(), Event::key(KEY_ENTER, false));
    }

    fn a_modifier_is_a_key_of_its_own() {
        keyboard();
        press("shift-a");
        assert_eq!(next_key(), Event::key(KEY_LEFTSHIFT, true));
        assert_eq!(next_key(), Event::key(KEY_A, true));
        assert_eq!(next_key(), Event::key(KEY_A, false));
        assert_eq!(next_key(), Event::key(KEY_LEFTSHIFT, false));
    }

    fn a_key_held_while_another_is_pressed_stays_held() {
        keyboard();
        // A, then B with A held, then B let go, then A: A isn't let go when B comes.
        press("a-b");
        assert_eq!(next_key(), Event::key(KEY_A, true));
        assert_eq!(next_key(), Event::key(KEY_B, true));
        assert_eq!(next_key(), Event::key(KEY_B, false));
        assert_eq!(next_key(), Event::key(KEY_A, false));
    }

    fn keys_keep_coming_past_the_end_of_the_endpoints_ring() {
        keyboard();
        // A TD each report, two reports a key: the ring of 63 goes round more than once.
        for _ in 0..50 {
            press("a");
            assert_eq!(next_key(), Event::key(KEY_A, true));
            assert_eq!(next_key(), Event::key(KEY_A, false));
        }
    }

    fn nothing_comes_when_nothing_happened() {
        let keyboard = keyboard();
        while keyboard.next_event().unwrap().is_some() {}
        for _ in 0..1_000 {
            assert_eq!(keyboard.next_event(), Ok(None));
        }
    }
}

hermes::ktest_main!("usb_keyboard");
