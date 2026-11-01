//! A key on QEMU's PL061, on the pin that `virt` wires its power button to, pressed from QEMU's monitor,
//! and through its own interrupt. The other edge is from QEMU's qtest, with what a key would do at its pin.
#![no_std]
#![no_main]

use hermes::input::{self, Event, InputDevice, KEY_POWER};
use hermes_drivers::input::InputRef;

const TRIES: u32 = 100_000_000;

fn key() -> InputRef {
    input::get("power_key").expect("it should have started")
}

fn next() -> Event {
    for _ in 0..TRIES {
        if let Some(event) = key().next_event().unwrap() {
            return event;
        }
        core::hint::spin_loop();
    }
    panic!("nothing came");
}

hermes::ktest! {
    fn nothing_comes_until_it_is_pressed() {
        assert_eq!(key().next_event(), Ok(None));
    }

    fn the_power_button_is_a_press_and_a_release_each_by_its_own_interrupt() {
        hermes::test::bench("monitor", format_args!("system_powerdown"));
        // It's only ever a pulse, and it's at both edges that it's seen.
        assert_eq!(next(), Event::key(KEY_POWER, true));
        assert_eq!(next(), Event::sync());
    }
}

hermes::ktest_main!("input_gpio_key");
