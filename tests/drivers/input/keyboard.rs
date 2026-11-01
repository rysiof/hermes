//! QEMU's `virtio-keyboard`, with its keys pressed from QEMU's monitor, as a person at its console would.
#![no_std]
#![no_main]

use hermes::input::{self, EV_KEY, EV_REL, EV_SYN, Event, KEY_A, KEY_B};
use hermes_drivers::input::InputRef;
use hermes_drivers::input::virtio::virtio_input0::INPUT;

const TRIES: u32 = 100_000_000;

fn keyboard() -> InputRef {
    input::get("input0").expect("it should have found it")
}

fn next() -> Event {
    for _ in 0..TRIES {
        if let Some(event) = keyboard().next_event().unwrap() {
            return event;
        }
        core::hint::spin_loop();
    }
    panic!("nothing came");
}

fn press(key: &str) {
    hermes::test::bench("monitor", format_args!("sendkey {} 1", key));
}

/// The next event, leaving out the end of each report and anything but this.
fn next_key() -> Event {
    loop {
        let event = next();
        if event.kind != EV_SYN {
            return event;
        }
    }
}

hermes::ktest! {
    fn it_says_what_it_is() {
        let mut name = [0; 32];
        let length = INPUT.name(&mut name).unwrap();
        assert_eq!(&name[..length], b"QEMU Virtio Keyboard");
    }

    fn it_says_what_it_can_do() {
        assert_eq!(INPUT.has_event(EV_KEY, KEY_A), Ok(true));
        assert_eq!(INPUT.has_event(EV_REL, 0), Ok(false));
    }

    fn a_press_and_a_release_come_each_with_its_end_of_report() {
        press("a");
        assert_eq!(next(), Event::key(KEY_A, true));
        assert_eq!(next(), Event::sync());
        assert_eq!(next(), Event::key(KEY_A, false));
        assert_eq!(next(), Event::sync());
    }

    fn different_keys_are_different() {
        press("b");
        assert_eq!(next_key(), Event::key(KEY_B, true));
        assert_eq!(next_key(), Event::key(KEY_B, false));
    }

    fn more_keys_than_it_has_buffers_keep_coming_if_each_is_taken() {
        // Its queue has 16, so this would stop part way if they weren't each given back.
        for _ in 0..40 {
            press("a");
            assert_eq!(next_key(), Event::key(KEY_A, true));
            assert_eq!(next_key(), Event::key(KEY_A, false));
        }
    }

    fn nothing_comes_when_nothing_happened() {
        while keyboard().next_event().unwrap().is_some() {}
        for _ in 0..10_000 {
            assert_eq!(keyboard().next_event(), Ok(None));
        }
    }
}

hermes::ktest_main!("input_keyboard");
