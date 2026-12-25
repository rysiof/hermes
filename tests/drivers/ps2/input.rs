//! q35's 8042, with QEMU's PS/2 keyboard and mouse on it as input devices. Keys are pressed from QEMU's
//! monitor, and the mouse is moved, clicked and scrolled by QMP's `input-send-event`. Nothing here reads the
//! controller: an event is there to be taken only if the port's interrupt brought its bytes.
#![no_std]
#![no_main]

use hermes::input::{
    self, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, EV_KEY, EV_REL, Event, KEY_A, KEY_B, REL_WHEEL, REL_X, REL_Y,
};
use hermes::ps2;
use hermes::time;
use hermes_drivers::input::InputRef;
use hermes_drivers::input::ps2_mouse::soc_i8042_60_port_1_mouse as mouse_driver;
use hermes_drivers::shared::port::{read8, write8};

/// Has the controller pass a byte on as though the mouse had sent it: its command D3, which QEMU has as a real
/// one does. Only this thread writes to the controller here. It has room for one, so this waits for the
/// interrupt to have taken it.
fn say_as_the_mouse(byte: u8) {
    write8(0x64, 0xd3);
    write8(0x60, byte);
    while read8(0x64) & 1 != 0 {
        core::hint::spin_loop();
    }
}

/// How long an event's waited for: the bench has done what was asked by the time it says so.
const PATIENCE_MS: u64 = 5_000;

fn keyboard() -> InputRef {
    input::get("kbd0").expect("the keyboard should have started")
}

fn mouse() -> InputRef {
    input::get("mouse0").expect("the mouse should have started")
}

fn next(device: InputRef) -> Event {
    let until = time::uptime_millis() + PATIENCE_MS;
    while time::uptime_millis() < until {
        if let Some(event) = device.next_event().unwrap() {
            return event;
        }
        core::hint::spin_loop();
    }
    panic!("nothing came");
}

/// The next event that isn't the end of a report.
fn next_change(device: InputRef) -> Event {
    loop {
        let event = next(device);
        if !event.is_sync() {
            return event;
        }
    }
}

fn press(key: &str) {
    hermes::test::bench("monitor", format_args!("sendkey {} 1", key));
}

fn send(events: &str) {
    hermes::test::bench(
        "qmp",
        format_args!(r#"{{"execute": "input-send-event", "arguments": {{"events": [{events}]}}}}"#),
    );
}

fn moved(axis: &str, value: i32) -> alloc::string::String {
    alloc::format!(r#"{{"type": "rel", "data": {{"axis": "{axis}", "value": {value}}}}}"#)
}

fn button(name: &str, down: bool) -> alloc::string::String {
    alloc::format!(r#"{{"type": "btn", "data": {{"down": {down}, "button": "{name}"}}}}"#)
}

fn rel(code: u16, value: i32) -> Event {
    Event {
        kind: EV_REL,
        code,
        value,
    }
}

/// Nothing changes for this long: the end of the last report, which `next_change` leaves, is all that may come.
fn quiet_for(device: InputRef, ms: u64) {
    let until = time::uptime_millis() + ms;
    while time::uptime_millis() < until {
        match device.next_event() {
            Ok(None) => {}
            Ok(Some(event)) if event.is_sync() => {}
            other => panic!("{other:?} came"),
        }
    }
}

extern crate alloc;

hermes::ktest! {
    fn both_ports_and_what_is_on_them_started() {
        assert!(ps2::get("ps2_kbd").is_some());
        assert!(ps2::get("ps2_aux").is_some());
        let _ = (keyboard(), mouse());
        // QEMU's mouse has a wheel, once it's asked the way Microsoft's is.
        assert!(mouse_driver::has_wheel());
    }

    fn a_key_goes_down_and_comes_up_each_with_the_end_of_its_report() {
        // The end of the last case's report, if there was one: they're in no order.
        quiet_for(keyboard(), 20);
        press("a");
        assert_eq!(next(keyboard()), Event::key(KEY_A, true));
        assert_eq!(next(keyboard()), Event::sync());
        assert_eq!(next(keyboard()), Event::key(KEY_A, false));
        assert_eq!(next(keyboard()), Event::sync());
    }

    fn keys_are_the_keys_that_were_pressed() {
        // Set 2 as the keyboard sent it: translated, `b` would be `n` and most of the rest nothing at all.
        for (name, code) in [
            ("b", KEY_B),
            ("1", 2),
            ("ret", 28),
            ("spc", 57),
            ("shift", 42),
            ("f7", 65),
            ("f12", 88),
            ("kp_5", 76),
            ("esc", 1),
        ] {
            press(name);
            assert_eq!(next_change(keyboard()), Event::key(code, true), "{name}");
            assert_eq!(next_change(keyboard()), Event::key(code, false), "{name}");
        }
    }

    fn the_keys_with_a_prefix_are_their_own() {
        for (name, code) in [
            ("up", 103),
            ("down", 108),
            ("left", 105),
            ("right", 106),
            ("ctrl_r", 97),
            ("alt_r", 100),
            ("kp_enter", 96),
            ("delete", 111),
            ("home", 102),
            ("pgdn", 109),
        ] {
            press(name);
            assert_eq!(next_change(keyboard()), Event::key(code, true), "{name}");
            assert_eq!(next_change(keyboard()), Event::key(code, false), "{name}");
        }
    }

    fn print_screen_and_pause_are_one_key_each() {
        press("print");
        assert_eq!(next_change(keyboard()), Event::key(99, true));
        assert_eq!(next_change(keyboard()), Event::key(99, false));
        press("pause");
        assert_eq!(next_change(keyboard()), Event::key(119, true));
        assert_eq!(next_change(keyboard()), Event::key(119, false));
        quiet_for(keyboard(), 20);
    }

    fn keys_held_together_come_in_the_order_pressed() {
        hermes::test::bench("monitor", format_args!("sendkey ctrl-alt-delete 1"));
        assert_eq!(next_change(keyboard()), Event::key(29, true));
        assert_eq!(next_change(keyboard()), Event::key(56, true));
        assert_eq!(next_change(keyboard()), Event::key(111, true));
        let mut released = [next_change(keyboard()), next_change(keyboard()), next_change(keyboard())];
        released.sort_by_key(|event| event.code);
        assert_eq!(released, [Event::key(29, false), Event::key(56, false), Event::key(111, false)]);
    }

    fn many_keys_keep_coming() {
        for _ in 0..50 {
            press("a");
            assert_eq!(next_change(keyboard()), Event::key(KEY_A, true));
            assert_eq!(next_change(keyboard()), Event::key(KEY_A, false));
        }
    }

    fn the_mouse_moves_right_and_down_the_screen_as_positive() {
        send(&alloc::format!("{}, {}", moved("x", 5), moved("y", 3)));
        assert_eq!(next(mouse()), rel(REL_X, 5));
        assert_eq!(next(mouse()), rel(REL_Y, 3));
        assert_eq!(next(mouse()), Event::sync());
        send(&alloc::format!("{}, {}", moved("x", -7), moved("y", -2)));
        assert_eq!(next(mouse()), rel(REL_X, -7));
        assert_eq!(next(mouse()), rel(REL_Y, -2));
        assert_eq!(next(mouse()), Event::sync());
        send(&moved("y", 100));
        assert_eq!(next(mouse()), rel(REL_Y, 100));
        assert_eq!(next(mouse()), Event::sync());
        // A key meanwhile is the keyboard's, and nothing of the mouse's.
        press("b");
        assert_eq!(next_change(keyboard()), Event::key(KEY_B, true));
        assert_eq!(next_change(keyboard()), Event::key(KEY_B, false));
        quiet_for(mouse(), 20);
    }

    fn its_buttons_are_reported_when_they_change() {
        for (name, code) in [("left", BTN_LEFT), ("right", BTN_RIGHT), ("middle", BTN_MIDDLE)] {
            send(&button(name, true));
            assert_eq!(next(mouse()), Event { kind: EV_KEY, code, value: 1 }, "{name}");
            assert_eq!(next(mouse()), Event::sync());
            // Moved with it down, it's still down, and that's not said again.
            send(&moved("x", 1));
            assert_eq!(next(mouse()), rel(REL_X, 1));
            assert_eq!(next(mouse()), Event::sync());
            send(&button(name, false));
            assert_eq!(next(mouse()), Event { kind: EV_KEY, code, value: 0 }, "{name}");
            assert_eq!(next(mouse()), Event::sync());
        }
    }

    fn its_wheel_turns_away_as_positive() {
        send(&button("wheel-up", true));
        assert_eq!(next(mouse()), rel(REL_WHEEL, 1));
        assert_eq!(next(mouse()), Event::sync());
        send(&button("wheel-up", false));
        send(&button("wheel-down", true));
        assert_eq!(next(mouse()), rel(REL_WHEEL, -1));
        assert_eq!(next(mouse()), Event::sync());
        send(&button("wheel-down", false));
        quiet_for(mouse(), 20);
    }

    fn a_packet_that_was_never_finished_takes_nothing_of_the_next_one() {
        // A whole packet passed on like that is one like any other: X by 4.
        for byte in [0x08, 4, 0, 0] {
            say_as_the_mouse(byte);
        }
        assert_eq!(next(mouse()), rel(REL_X, 4));
        assert_eq!(next(mouse()), Event::sync());
        // The first byte of one whose others were lost, and then, more than half a second later, a movement.
        // Were the two run together it'd be X by 8 and Y by -6.
        say_as_the_mouse(0x08);
        quiet_for(mouse(), 600);
        send(&moved("x", 6));
        assert_eq!(next(mouse()), rel(REL_X, 6));
        assert_eq!(next(mouse()), Event::sync());
        quiet_for(mouse(), 20);
    }

    fn a_port_held_off_keeps_its_keys_until_it_is_let_go() {
        let port = ps2::get("ps2_kbd").unwrap();
        port.disable_callback().unwrap();
        press("a");
        quiet_for(keyboard(), 100);
        // The other port's still its own.
        send(&moved("x", 2));
        assert_eq!(next(mouse()), rel(REL_X, 2));
        assert_eq!(next(mouse()), Event::sync());
        quiet_for(keyboard(), 20);
        port.enable_callback().unwrap();
        assert_eq!(next_change(keyboard()), Event::key(KEY_A, true));
        assert_eq!(next_change(keyboard()), Event::key(KEY_A, false));
    }

    fn nothing_was_lost_and_nothing_comes_when_nothing_happened() {
        assert_eq!(hermes_drivers::input::ps2_keyboard::soc_i8042_60_port_0_keyboard::KEYBOARD.dropped(), 0);
        assert_eq!(mouse_driver::MOUSE.dropped(), 0);
        assert_eq!(hermes_drivers::ps2::i8042::soc_i8042_60::CONTROLLER.errors(), 0);
        quiet_for(keyboard(), 20);
        quiet_for(mouse(), 20);
    }
}

hermes::ktest_main!("ps2_input");
