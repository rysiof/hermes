//! The 8042, its ports, and a keyboard and a mouse on them, against [`super::model`].

use super::i8042::{Port, RING, Turn, config};
use super::keyboard::{self, KEY_PAUSE, Set2, key_of};
use super::model::{Bench, POWER_ON_CONFIG, patience, pump, pump_interrupted};
use super::mouse::{self, Packets};
use super::{Ps2, Ps2Error};
use crate::input::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, EV_KEY, EV_REL, Event, KEY_A, KEY_B, REL_WHEEL, REL_X, REL_Y};
use std::sync::Mutex;
use std::vec;
use std::vec::Vec;

/// What callbacks were given, each test's under a number of its own, as a callback is only a function.
static HEARD: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

fn listener() -> usize {
    let mut heard = HEARD.lock().unwrap();
    heard.push(Vec::new());
    heard.len() - 1
}

fn hear(arg: usize, byte: u8) {
    HEARD.lock().unwrap()[arg].push(byte);
}

fn heard(arg: usize) -> Vec<u8> {
    core::mem::take(&mut HEARD.lock().unwrap()[arg])
}

fn rel(code: u16, value: i32) -> Event {
    Event {
        kind: EV_REL,
        code,
        value,
    }
}

fn button(code: u16, down: bool) -> Event {
    Event {
        kind: EV_KEY,
        code,
        value: i32::from(down),
    }
}

fn keys(bytes: &[u8]) -> Vec<Event> {
    let mut decoder = Set2::new();
    let mut events = Vec::new();
    for byte in bytes {
        decoder.feed(*byte, 0, &mut |event| events.push(event));
    }
    events.retain(|event| !event.is_sync());
    events
}

#[test]
fn it_starts_with_both_ports_held_off_no_interrupts_and_no_translation() {
    let bench = Bench::started(|_| {});
    let config = bench.model(|model| model.config);
    assert_eq!(config & config::TRANSLATE, 0);
    assert_eq!(config & (config::FIRST_INTERRUPT | config::SECOND_INTERRUPT), 0);
    assert_eq!(
        config & (config::FIRST_HELD | config::SECOND_HELD),
        config::FIRST_HELD | config::SECOND_HELD
    );
    let controller = bench.controller.lock().unwrap();
    assert!(controller.has(Port::First) && controller.has(Port::Second));
    assert!(!controller.allowed(Port::First) && !controller.allowed(Port::Second));
}

#[test]
fn it_never_writes_while_the_controller_still_has_the_last_thing_written() {
    let bench = Bench::started(|model| model.busy_reads = 7);
    bench.first.config(None).unwrap();
    bench.second.config(None).unwrap();
    bench.first.write(0xee).unwrap();
    bench.second.write(0xf2).unwrap();
    bench.first.disable_callback().unwrap();
    assert_eq!(bench.model(|model| model.writes_while_busy), 0);
}

#[test]
fn a_controller_that_never_takes_what_its_given_is_given_up_on() {
    let bench = Bench::new(|model| model.stuck = true);
    assert_eq!(bench.start(), Err(Ps2Error::Timeout));
    assert_eq!(bench.model(|model| model.writes_while_busy), 0);
    assert_eq!(bench.first.write(0xee), Err(Ps2Error::NoDevice));
}

#[test]
fn a_controller_that_never_answers_is_given_up_on() {
    let bench = Bench::new(|model| model.mute = true);
    assert_eq!(bench.start(), Err(Ps2Error::Timeout));
}

#[test]
fn a_failed_self_test_stops_it() {
    let bench = Bench::new(|model| model.self_test = 0xfc);
    assert_eq!(bench.start(), Err(Ps2Error::Device));
    assert!(!bench.controller.lock().unwrap().has(Port::First));
    assert_eq!(bench.first.config(None), Err(Ps2Error::NoDevice));
}

#[test]
fn a_self_test_that_puts_the_configuration_back_has_it_written_again() {
    let bench = Bench::started(|model| model.self_test_resets = true);
    assert_ne!(POWER_ON_CONFIG & config::TRANSLATE, 0);
    assert_eq!(bench.model(|model| model.config) & config::TRANSLATE, 0);
    assert_eq!(bench.model(|model| model.irqs()), (false, false));
    // And with a key held down through it, whose codes get through while the ports are let go, more of them
    // than are ever thrown away at once: they aren't taken for the answers that follow, as the ports are held
    // again before anything's asked.
    for second_port in [true, false] {
        let bench = Bench::started(|model| {
            model.self_test_resets = true;
            model.second_port = second_port;
            model.keyboard.say(&[0x1c; 200]);
        });
        let controller = bench.controller.lock().unwrap();
        assert!(controller.has(Port::First));
        assert_eq!(controller.has(Port::Second), second_port);
        assert_eq!(bench.model(|model| model.config) & config::TRANSLATE, 0);
    }
}

#[test]
fn what_was_waiting_before_it_started_isnt_taken_for_an_answer() {
    let bench = Bench::new(|model| {
        // Not held, and with things to say: a key held down through boot.
        model.config = POWER_ON_CONFIG;
        model.keyboard.say(&[0x1c, 0x1c, 0x1c]);
    });
    bench.start().unwrap();
    assert_eq!(bench.model(|model| model.config) & config::TRANSLATE, 0);
    assert!(bench.controller.lock().unwrap().has(Port::Second));
}

#[test]
fn a_controller_with_one_port_has_one() {
    let bench = Bench::started(|model| model.second_port = false);
    assert!(bench.controller.lock().unwrap().has(Port::First));
    assert!(!bench.controller.lock().unwrap().has(Port::Second));
    assert_eq!(bench.second.config(None), Err(Ps2Error::NoDevice));
    assert_eq!(bench.second.write(0xff), Err(Ps2Error::NoDevice));
    assert_eq!(bench.second.read(), Err(Ps2Error::NoDevice));
    assert!(bench.model(|model| model.mouse.commands.is_empty()));
    bench.first.config(None).unwrap();
}

#[test]
fn a_port_that_fails_its_test_isnt_used_and_with_neither_theres_no_controller() {
    let bench = Bench::started(|model| model.second_test = 1);
    assert!(!bench.controller.lock().unwrap().has(Port::Second));
    assert!(bench.controller.lock().unwrap().has(Port::First));
    let bench = Bench::started(|model| model.first_test = 3);
    assert!(!bench.controller.lock().unwrap().has(Port::First));
    assert!(bench.controller.lock().unwrap().has(Port::Second));
    let bench = Bench::new(|model| {
        model.first_test = 3;
        model.second_test = 2;
    });
    assert_eq!(bench.start(), Err(Ps2Error::NoDevice));
}

#[test]
fn a_write_to_the_second_port_reaches_the_mouse_and_only_it() {
    let bench = Bench::started(|_| {});
    bench.second.config(None).unwrap();
    bench.first.config(None).unwrap();
    bench.second.write(0xf2).unwrap();
    bench.first.write(0xee).unwrap();
    assert_eq!(bench.model(|model| model.mouse.commands.clone()), [0xf2]);
    assert_eq!(bench.model(|model| model.keyboard.commands.clone()), [0xee]);
    assert_eq!(bench.second.read(), Ok(0xfa));
    assert_eq!(bench.second.read(), Ok(0x00));
    assert_eq!(bench.first.read(), Ok(0xee));
    assert_eq!(bench.first.read(), Err(Ps2Error::Timeout));
    assert_eq!(bench.second.read(), Err(Ps2Error::Timeout));
}

#[test]
fn each_byte_goes_to_the_port_the_status_says_whoever_looked() {
    let bench = Bench::started(|_| {});
    let listener = listener();
    bench.first.config(Some((hear, listener))).unwrap();
    bench.second.config(None).unwrap();
    bench.model(|model| {
        model.mouse.say(&[1, 2]);
        model.keyboard.say(&[0x1c]);
        model.mouse.say(&[3]);
    });
    // The second port's reader finds the first's byte on the way, which is its callback's.
    let mut read = Vec::new();
    while let Ok(byte) = bench.second.read() {
        read.push(byte);
    }
    assert_eq!(read, [1, 2, 3]);
    assert_eq!(heard(listener), [0x1c]);
    assert_eq!(bench.first.read(), Err(Ps2Error::Timeout));
}

#[test]
fn a_callback_takes_bytes_from_then_on_and_what_was_waiting_for_a_reader_before_them() {
    let bench = Bench::started(|_| {});
    bench.first.config(None).unwrap();
    bench.second.config(None).unwrap();
    // The first half of a code, before there's a callback, and the second after.
    bench.model(|model| {
        model.keyboard.say(&[0xe0]);
        model.mouse.say(&[0x44]);
    });
    pump(&bench.controller);
    let listener = listener();
    bench.first.config(Some((hear, listener))).unwrap();
    assert_eq!(heard(listener), [0xe0], "with nothing new to interrupt for it");
    bench.model(|model| model.keyboard.say(&[0x75, 0x33]));
    pump(&bench.controller);
    assert_eq!(heard(listener), [0x75, 0x33]);
    assert_eq!(bench.first.read(), Err(Ps2Error::Timeout));
    // The other port's is still its reader's.
    assert_eq!(bench.second.read(), Ok(0x44));
    bench.first.config(None).unwrap();
    bench.model(|model| model.keyboard.say(&[0x44]));
    assert_eq!(bench.first.read(), Ok(0x44));
    assert_eq!(heard(listener), []);
}

#[test]
fn bytes_come_in_order_though_an_interrupt_lands_between_taking_one_and_handing_it_over() {
    let bench = Bench::started(|_| {});
    let (first, second) = (listener(), listener());
    bench.first.config(Some((hear, first))).unwrap();
    bench.second.config(Some((hear, second))).unwrap();
    // A key coming up: the wrong way round, it's the key going down, and then a release of whatever's next.
    bench.model(|model| {
        model.keyboard.say(&[0xf0, 0x1c, 0x32]);
        model.mouse.say(&[0x08, 1, 2]);
    });
    pump_interrupted(&bench.controller);
    assert_eq!(heard(first), [0xf0, 0x1c, 0x32]);
    assert_eq!(heard(second), [0x08, 1, 2]);
    // And the turn's given up at the end of it, for the next interrupt to have.
    bench.model(|model| model.keyboard.say(&[0xf0, 0x32]));
    pump(&bench.controller);
    assert_eq!(heard(first), [0xf0, 0x32]);
}

#[test]
fn a_callback_reads_what_is_there_already_and_isnt_kept_waiting_for_more() {
    let bench = Bench::started(|_| {});
    bench.second.config(None).unwrap();
    bench.model(|model| model.mouse.say(&[0x44]));
    pump(&bench.controller);
    bench.first.config(Some((hear, listener()))).unwrap();
    bench.model(|model| model.keyboard.say(&[1]));
    // A byte on its way to the first port's callback: this is what that sees of the second.
    let mut turn = Turn::new(0);
    assert!(bench.controller.lock().unwrap().take(&mut turn).is_some());
    bench.model(|model| model.mouse.say(&[0x55]));
    assert_eq!(bench.second.read(), Ok(0x44));
    assert_eq!(bench.second.read(), Err(Ps2Error::Busy));
    // Its own port's bytes are never a reader's.
    assert_eq!(bench.first.read(), Err(Ps2Error::Busy));
    // A reader on another CPU is no callback, and has only to wait.
    assert_eq!(bench.controller.lock().unwrap().pop(Port::Second, 1), Ok(None));
    // And once the callback's returned, so has one here.
    assert!(bench.controller.lock().unwrap().take(&mut turn).is_none());
    assert_eq!(bench.second.read(), Ok(0x55));
    assert_eq!(bench.second.read(), Err(Ps2Error::Timeout));
}

#[test]
fn starting_it_again_forgets_whose_turn_it_was() {
    let bench = Bench::started(|_| {});
    let listener = listener();
    bench.first.config(Some((hear, listener))).unwrap();
    bench.model(|model| model.keyboard.say(&[1]));
    let mut turn = Turn::new(0);
    assert!(bench.controller.lock().unwrap().take(&mut turn).is_some());
    bench.start().unwrap();
    bench.first.config(Some((hear, listener))).unwrap();
    bench.model(|model| model.keyboard.say(&[2]));
    pump(&bench.controller);
    assert_eq!(heard(listener), [2]);
}

#[test]
fn a_port_held_off_keeps_what_its_device_has_to_say_until_its_let_go() {
    let bench = Bench::started(|_| {});
    let (first, second) = (listener(), listener());
    bench.first.config(Some((hear, first))).unwrap();
    bench.second.config(Some((hear, second))).unwrap();
    bench.first.disable_callback().unwrap();
    assert!(!bench.controller.lock().unwrap().allowed(Port::First));
    bench.model(|model| {
        model.keyboard.say(&[0x1c, 0xf0, 0x1c]);
        model.mouse.say(&[9]);
    });
    pump(&bench.controller);
    assert_eq!(heard(first), []);
    assert_eq!(heard(second), [9]);
    assert_eq!(bench.model(|model| model.irqs()), (false, false));
    bench.first.enable_callback().unwrap();
    assert_eq!(bench.model(|model| model.irqs()), (true, false));
    pump(&bench.controller);
    assert_eq!(heard(first), [0x1c, 0xf0, 0x1c]);
    assert_eq!(bench.model(|model| model.irqs()), (false, false));
}

#[test]
fn each_ports_bytes_interrupt_on_its_own_line_once_its_configured() {
    let bench = Bench::started(|_| {});
    bench.model(|model| model.mouse.say(&[7]));
    assert_eq!(bench.model(|model| model.irqs()), (false, false));
    bench.second.config(None).unwrap();
    assert_eq!(bench.model(|model| model.irqs()), (false, true));
    assert_eq!(bench.second.read(), Ok(7));
    bench.first.config(None).unwrap();
    bench.model(|model| model.keyboard.say(&[8]));
    assert_eq!(bench.model(|model| model.irqs()), (true, false));
}

#[test]
fn a_byte_damaged_on_the_wire_is_thrown_away_and_counted() {
    for damage in [1 << 7, 1 << 6] {
        let bench = Bench::started(|_| {});
        bench.first.config(None).unwrap();
        bench.model(|model| {
            model.damage_next = damage;
            model.keyboard.say(&[0x55, 0x66]);
        });
        assert_eq!(bench.first.read(), Ok(0x66));
        assert_eq!((bench.first.damaged(), bench.second.damaged()), (1, 0));
        bench.second.config(None).unwrap();
        bench.model(|model| {
            model.damage_next = damage;
            model.mouse.say(&[0x77]);
        });
        assert_eq!(bench.second.read(), Err(Ps2Error::Timeout));
        assert_eq!((bench.first.damaged(), bench.second.damaged()), (1, 1));
    }
}

#[test]
fn bytes_nobody_reads_are_lost_past_a_ringful_and_counted() {
    let bench = Bench::started(|_| {});
    bench.first.config(None).unwrap();
    let said: Vec<u8> = (0..RING as u8 + 3).collect();
    bench.model(|model| model.keyboard.say(&said));
    pump(&bench.controller);
    assert_eq!(bench.controller.lock().unwrap().dropped(Port::First), 3);
    for expected in &said[..RING] {
        assert_eq!(bench.first.read(), Ok(*expected));
    }
    assert_eq!(bench.first.read(), Err(Ps2Error::Timeout));
}

#[test]
fn nothing_is_taken_from_a_controller_that_hasnt_started() {
    let bench = Bench::new(|model| model.keyboard.say(&[1]));
    assert!(bench.controller.lock().unwrap().take(&mut Turn::new(0)).is_none());
    // Not so much as looked at: the byte's still the keyboard's to give.
    assert!(bench.model(|model| model.unread()));
    assert_eq!(
        bench
            .controller
            .lock()
            .unwrap()
            .write(Port::First, 0xff, &mut patience()),
        Err(Ps2Error::NoDevice)
    );
}

#[test]
fn set_2s_codes_are_their_keys() {
    // From the scan code tables of the keyboards' own documentation, a row of each kind.
    for (code, key) in [
        (0x1c, KEY_A),
        (0x32, KEY_B),
        (0x16, 2),
        (0x45, 11),
        (0x5a, 28),
        (0x29, 57),
        (0x76, 1),
        (0x12, 42),
        (0x59, 54),
        (0x14, 29),
        (0x11, 56),
        (0x05, 59),
        (0x83, 65),
        (0x07, 88),
        (0x66, 14),
        (0x0d, 15),
        (0x7c, 55),
        (0x70, 82),
    ] {
        assert_eq!(key_of(code, false), Some(key), "{code:#x}");
    }
    for (code, key) in [
        (0x75, 103),
        (0x72, 108),
        (0x6b, 105),
        (0x74, 106),
        (0x14, 97),
        (0x11, 100),
        (0x5a, 96),
        (0x71, 111),
        (0x7c, 99),
    ] {
        assert_eq!(key_of(code, true), Some(key), "e0 {code:#x}");
    }
    assert_eq!(key_of(0x00, false), None);
    assert_eq!(key_of(0x84, false), None);
    assert_eq!(key_of(0xff, false), None);
    assert_eq!(key_of(0x1c, true), None);
    // No key has two codes.
    let mut seen = vec![false; 256];
    for code in 0..=0xffu8 {
        for extended in [false, true] {
            if let Some(key) = key_of(code, extended) {
                assert!(!core::mem::replace(&mut seen[usize::from(key)], true), "{key} twice");
            }
        }
    }
    assert_eq!(seen.iter().filter(|seen| **seen).count(), 107);
}

#[test]
fn a_key_goes_down_and_comes_up_each_with_the_end_of_its_report() {
    let mut decoder = Set2::new();
    let mut events = Vec::new();
    for byte in [0x1c, 0xf0, 0x1c] {
        decoder.feed(byte, 0, &mut |event| events.push(event));
    }
    assert_eq!(
        events,
        [
            Event::key(KEY_A, true),
            Event::sync(),
            Event::key(KEY_A, false),
            Event::sync()
        ]
    );
}

#[test]
fn extended_keys_are_other_keys_than_the_codes_they_share() {
    assert_eq!(
        keys(&[0x14, 0xe0, 0x14, 0xe0, 0xf0, 0x14, 0xf0, 0x14]),
        [
            Event::key(29, true),
            Event::key(97, true),
            Event::key(97, false),
            Event::key(29, false)
        ]
    );
    // The prefix is for one code only.
    assert_eq!(keys(&[0xe0, 0x75, 0x75]), [Event::key(103, true), Event::key(72, true)]);
    assert_eq!(
        keys(&[0xf0, 0x1c, 0x1c]),
        [Event::key(KEY_A, false), Event::key(KEY_A, true)]
    );
}

#[test]
fn print_screens_shift_that_wasnt_pressed_is_passed_over() {
    assert_eq!(
        keys(&[0xe0, 0x12, 0xe0, 0x7c, 0xe0, 0xf0, 0x7c, 0xe0, 0xf0, 0x12]),
        [Event::key(99, true), Event::key(99, false)]
    );
    // A real left shift has no prefix.
    assert_eq!(keys(&[0x12]), [Event::key(42, true)]);
    // Nor is it a code of no key, to be counted with those.
    let mut decoder = Set2::new();
    for byte in [0xe0, 0x12, 0xe0, 0xf0, 0x59] {
        decoder.feed(byte, 0, &mut |_| panic!("a shift that wasn't pressed"));
    }
    assert_eq!(decoder.unknown(), 0);
}

#[test]
fn pause_is_eight_bytes_down_and_nothing_up() {
    let pause = [0xe1, 0x14, 0x77, 0xe1, 0xf0, 0x14, 0xf0, 0x77];
    assert_eq!(
        keys(&pause),
        [Event::key(KEY_PAUSE, true), Event::key(KEY_PAUSE, false)]
    );
    // And what follows is itself, with nothing of Pause's left over.
    let mut then = pause.to_vec();
    then.extend([0x1c, 0x77]);
    assert_eq!(keys(&then)[2..], [Event::key(KEY_A, true), Event::key(69, true)]);
}

#[test]
fn answers_and_codes_of_no_key_arent_keys() {
    let mut decoder = Set2::new();
    let mut events = Vec::new();
    for byte in [0xfa, 0xaa, 0xee, 0x00, 0xff, 0xfe, 0x02, 0xe0, 0x1c] {
        decoder.feed(byte, 0, &mut |event| events.push(event));
    }
    assert_eq!(events, []);
    assert_eq!(decoder.unknown(), 2);
    // An answer in the middle of a code loses its start, not the next key.
    assert_eq!(
        keys(&[0xf0, 0xfa, 0x1c, 0xe0, 0xfa, 0x75]),
        [Event::key(KEY_A, true), Event::key(72, true)]
    );
}

#[test]
fn a_byte_lost_from_a_keys_code_leaves_the_next_key_itself() {
    let events = |bytes: &[(u8, u32)]| {
        let mut decoder = Set2::new();
        let mut events = Vec::new();
        for (byte, damaged) in bytes {
            decoder.feed(*byte, *damaged, &mut |event| events.push(event));
        }
        events.retain(|event| !event.is_sync());
        events
    };
    // F0, then A's code lost, then B going down, which isn't B coming up.
    assert_eq!(events(&[(0xf0, 0), (0x32, 1)]), [Event::key(KEY_B, true)]);
    assert_eq!(events(&[(0xe0, 0), (0x75, 1)]), [Event::key(72, true)]);
    // Half of Pause, which would have taken the five after it for its own.
    assert_eq!(events(&[(0xe1, 0), (0x14, 0), (0x1c, 3)]), [Event::key(KEY_A, true)]);
    // One lost before the code began is no reason to lose any of it.
    assert_eq!(events(&[(0xe0, 7), (0xf0, 7), (0x75, 7)]), [Event::key(103, false)]);
}

#[test]
fn a_keyboard_is_reset_put_in_set_2_and_set_scanning() {
    let bench = Bench::started(|model| {
        model.keyboard.power_on_set = 1;
        model.keyboard.say(&[0x1e, 0x9e]);
    });
    keyboard::start(&bench.first).unwrap();
    assert_eq!(
        bench.model(|model| model.keyboard.commands.clone()),
        [0xff, 0xf0, 2, 0xf0, 0, 0xf4]
    );
    assert!(bench.model(|model| model.keyboard.scanning));
    let listener = listener();
    bench.first.config(Some((hear, listener))).unwrap();
    bench.model(|model| {
        model.keyboard.key(&[0x1c], &[0x1e]);
        model.keyboard.key(&[0xf0, 0x1c], &[0x9e]);
        model.keyboard.key(&[0x32], &[0x30]);
    });
    pump(&bench.controller);
    assert_eq!(
        keys(&heard(listener)),
        [
            Event::key(KEY_A, true),
            Event::key(KEY_A, false),
            Event::key(KEY_B, true)
        ]
    );
}

#[test]
fn a_keyboard_that_wont_leave_its_set_isnt_used() {
    let bench = Bench::started(|model| {
        model.keyboard.power_on_set = 3;
        model.keyboard.fixed_set = true;
    });
    assert_eq!(keyboard::start(&bench.first), Err(Ps2Error::Unsupported));
}

#[test]
fn a_byte_a_device_asks_for_again_is_sent_again_but_not_for_ever() {
    let bench = Bench::started(|model| model.keyboard.resends = 2);
    keyboard::start(&bench.first).unwrap();
    assert_eq!(
        bench.model(|model| model.keyboard.commands.clone())[..4],
        [0xff, 0xff, 0xff, 0xf0]
    );
    let bench = Bench::started(|model| model.keyboard.resends = 3);
    assert_eq!(keyboard::start(&bench.first), Err(Ps2Error::Device));
    assert_eq!(bench.model(|model| model.keyboard.commands.clone()), [0xff, 0xff, 0xff]);
}

#[test]
fn a_device_that_says_nothing_or_fails_its_own_test_isnt_started() {
    let bench = Bench::started(|model| model.keyboard.silent = true);
    assert_eq!(keyboard::start(&bench.first), Err(Ps2Error::Timeout));
    let bench = Bench::started(|model| model.mouse.silent = true);
    assert_eq!(mouse::start(&bench.second), Err(Ps2Error::Timeout));
    let bench = Bench::started(|_| {});
    bench.first.config(None).unwrap();
    // Whatever it was saying before is passed over on the way to its acknowledgement.
    bench.model(|model| model.keyboard.say(&[0x1c, 0xf0, 0x1c]));
    assert_eq!(super::send(&bench.first, 0xf5), Ok(()));
    let bench = Bench::started(|model| model.keyboard.self_test = 0xfc);
    assert_eq!(keyboard::start(&bench.first), Err(Ps2Error::Device));
    assert_eq!(bench.model(|model| model.keyboard.commands.clone()), [0xff]);
}

#[test]
fn what_doesnt_say_its_a_mouse_after_its_reset_isnt_started_as_one() {
    // A keyboard in the mouse's port says its self-test passed, and nothing more.
    let bench = Bench::started(|model| model.mouse.reset_kind = None);
    assert_eq!(mouse::start(&bench.second), Err(Ps2Error::Timeout));
    assert_eq!(bench.model(|model| model.mouse.commands.clone()), [0xff]);
    let bench = Bench::started(|model| model.mouse.reset_kind = Some(2));
    assert_eq!(mouse::start(&bench.second), Err(Ps2Error::Unsupported));
    assert_eq!(bench.model(|model| model.mouse.commands.clone()), [0xff]);
}

#[test]
fn a_mouse_with_a_wheel_is_asked_for_it_and_sends_four_bytes() {
    let bench = Bench::started(|_| {});
    assert_eq!(mouse::start(&bench.second), Ok(true));
    assert_eq!(
        bench.model(|model| model.mouse.commands.clone()),
        [0xff, 0xf3, 200, 0xf3, 100, 0xf3, 80, 0xf2, 0xf4]
    );
    assert!(bench.model(|model| model.keyboard.commands.is_empty()));
    let listener = listener();
    bench.second.config(Some((hear, listener))).unwrap();
    bench.model(|model| {
        model.mouse.moved(5, -3, 0, 0);
        model.mouse.moved(0, 0, -1, 0b001);
        model.mouse.moved(-200, 100, 2, 0b001);
        model.mouse.moved(0, 0, 0, 0b110);
        model.mouse.moved(0, 0, 0, 0b110);
    });
    pump(&bench.controller);
    let mut packets = Packets::new(true);
    let mut events = Vec::new();
    for byte in heard(listener) {
        packets.feed(byte, 0, 0, &mut |event| events.push(event));
    }
    assert_eq!(
        events,
        [
            rel(REL_X, 5),
            rel(REL_Y, 3),
            Event::sync(),
            rel(REL_WHEEL, 1),
            button(BTN_LEFT, true),
            Event::sync(),
            rel(REL_X, -200),
            rel(REL_Y, -100),
            rel(REL_WHEEL, -2),
            Event::sync(),
            button(BTN_LEFT, false),
            button(BTN_RIGHT, true),
            button(BTN_MIDDLE, true),
            Event::sync(),
        ]
    );
}

#[test]
fn a_mouse_without_a_wheel_sends_three() {
    let bench = Bench::started(|model| model.mouse.has_wheel = false);
    assert_eq!(mouse::start(&bench.second), Ok(false));
    let listener = listener();
    bench.second.config(Some((hear, listener))).unwrap();
    bench.model(|model| {
        model.mouse.moved(1, 1, 0, 0);
        model.mouse.moved(-1, -1, 0, 0);
    });
    pump(&bench.controller);
    let mut packets = Packets::new(false);
    let mut events = Vec::new();
    for byte in heard(listener) {
        packets.feed(byte, 0, 0, &mut |event| events.push(event));
    }
    assert_eq!(
        events,
        [
            rel(REL_X, 1),
            rel(REL_Y, -1),
            Event::sync(),
            rel(REL_X, -1),
            rel(REL_Y, 1),
            Event::sync()
        ]
    );
}

#[test]
fn a_stream_joined_part_way_through_finds_where_packets_start() {
    let mut packets = Packets::new(false);
    let mut events = Vec::new();
    // The tail of a packet whose bytes couldn't be first bytes, then a whole one.
    for byte in [0x03, 0xf4, 0x08, 2, 0] {
        packets.feed(byte, 0, 0, &mut |event| events.push(event));
    }
    assert_eq!(events, [rel(REL_X, 2), Event::sync()]);
    assert_eq!(packets.discarded(), 2);
}

#[test]
fn a_packet_that_lost_a_byte_on_the_wire_takes_none_of_the_next_ones() {
    let bench = Bench::started(|_| {});
    let listener = listener();
    bench.second.config(Some((hear, listener))).unwrap();
    let mut packets = Packets::new(false);
    let mut events = Vec::new();
    let mut decode = || {
        pump(&bench.controller);
        for byte in heard(listener) {
            packets.feed(byte, bench.second.damaged(), 0, &mut |event| events.push(event));
        }
    };
    bench.model(|model| model.mouse.say(&[0x08, 5]));
    decode();
    // Its third is damaged, and the next packet's follow at once.
    bench.model(|model| {
        model.damage_next = 1 << 7;
        model.mouse.say(&[3, 0x09, 1, 1, 0x08, 0x08, 0]);
    });
    decode();
    assert_eq!(packets.discarded(), 1);
    assert_eq!(
        events,
        [
            rel(REL_X, 1),
            rel(REL_Y, -1),
            button(BTN_LEFT, true),
            Event::sync(),
            rel(REL_X, 8),
            button(BTN_LEFT, false),
            Event::sync()
        ]
    );
}

#[test]
fn a_packet_that_lost_a_byte_with_nobody_the_wiser_ends_after_half_a_second() {
    let mut packets = Packets::new(false);
    let mut events = Vec::new();
    // Two bytes of three, and the mouse at rest for a while, and then a whole one.
    for (byte, now) in [(0x08, 1000), (5, 1001), (0x08, 1502), (2, 1503), (0, 1504)] {
        packets.feed(byte, 0, now, &mut |event| events.push(event));
    }
    assert_eq!(core::mem::take(&mut events), [rel(REL_X, 2), Event::sync()]);
    assert_eq!(packets.discarded(), 1);
    // Anything less is only slow, and any time at all may go by between packets.
    for (byte, now) in [(0x08, 9000), (0, 9500), (3, 10_000)] {
        packets.feed(byte, 0, now, &mut |event| events.push(event));
    }
    assert_eq!(events, [rel(REL_Y, -3), Event::sync()]);
    assert_eq!(packets.discarded(), 1);
}

#[test]
fn a_packet_that_overflowed_is_thrown_away_buttons_and_all() {
    let mut packets = Packets::new(false);
    let mut events = Vec::new();
    for byte in [0x48, 0xff, 0, 0x89, 0, 0xff, 0x09, 1, 0] {
        packets.feed(byte, 0, 0, &mut |event| events.push(event));
    }
    assert_eq!(events, [rel(REL_X, 1), button(BTN_LEFT, true), Event::sync()]);
    assert_eq!(packets.discarded(), 2);
}

#[test]
fn a_packet_that_changes_nothing_is_no_report() {
    let mut packets = Packets::new(false);
    let mut events = Vec::new();
    for byte in [0x09, 0, 0, 0x09, 0, 0, 0x08, 0, 0] {
        packets.feed(byte, 0, 0, &mut |event| events.push(event));
    }
    assert_eq!(
        events,
        [
            button(BTN_LEFT, true),
            Event::sync(),
            button(BTN_LEFT, false),
            Event::sync()
        ]
    );
}
