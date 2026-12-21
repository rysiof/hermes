//! q35's 8042 through the `ps2` class alone, with no driver for what's on its ports: bytes written to QEMU's
//! keyboard and mouse and their answers read, and a key's scan codes given to a callback as the keyboard sent
//! them.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use hermes::ps2::{self, Ps2Error, Ps2Ref};
use hermes::time;

const ACK: u8 = 0xfa;

fn first() -> Ps2Ref {
    ps2::get("ps2_kbd").expect("the first port should have started")
}

fn second() -> Ps2Ref {
    ps2::get("ps2_aux").expect("the second port should have started")
}

static HEARD: [AtomicU8; 64] = [const { AtomicU8::new(0) }; 64];
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ARGUMENT: AtomicUsize = AtomicUsize::new(0);

fn hear(arg: usize, byte: u8) {
    ARGUMENT.store(arg, Ordering::Relaxed);
    let at = COUNT.load(Ordering::Relaxed);
    if at < HEARD.len() {
        HEARD[at].store(byte, Ordering::Relaxed);
        COUNT.store(at + 1, Ordering::Release);
    }
}

/// Waits for this many bytes to have been heard, and takes them.
fn heard<const N: usize>() -> [u8; N] {
    let until = time::uptime_millis() + 5_000;
    while COUNT.load(Ordering::Acquire) < N {
        assert!(
            time::uptime_millis() < until,
            "only {} of {N} bytes came",
            COUNT.load(Ordering::Acquire)
        );
        core::hint::spin_loop();
    }
    let bytes = core::array::from_fn(|index| HEARD[index].load(Ordering::Relaxed));
    quiet_for(20);
    assert_eq!(COUNT.swap(0, Ordering::AcqRel), N, "more came than {bytes:x?}");
    bytes
}

fn quiet_for(ms: u64) {
    let before = COUNT.load(Ordering::Acquire);
    let until = time::uptime_millis() + ms;
    while time::uptime_millis() < until {
        core::hint::spin_loop();
    }
    assert_eq!(COUNT.load(Ordering::Acquire), before);
}

fn press(key: &str) {
    hermes::test::bench("monitor", format_args!("sendkey {} 1", key));
}

hermes::ktest! {
    fn a_keyboard_answers_on_the_first_port() {
        let port = first();
        port.config(None).unwrap();
        // Echo, which it answers with itself.
        port.write(0xee).unwrap();
        assert_eq!(port.read(), Ok(0xee));
        // Identify: an MF2 keyboard, and not `ab 41`, which is what translation would make of it.
        port.write(0xf2).unwrap();
        assert_eq!(port.read(), Ok(ACK));
        assert_eq!(port.read(), Ok(0xab));
        assert_eq!(port.read(), Ok(0x83));
        assert_eq!(port.read(), Err(Ps2Error::Timeout));
    }

    fn a_mouse_answers_on_the_second() {
        let port = second();
        port.config(None).unwrap();
        // Reset: its acknowledgement, its self-test passed, and that it's a plain mouse.
        port.write(0xff).unwrap();
        assert_eq!(port.read(), Ok(ACK));
        assert_eq!(port.read(), Ok(0xaa));
        assert_eq!(port.read(), Ok(0x00));
        // A keyboard has no such command as "set sample rate" with that answer; a mouse takes its argument.
        port.write(0xf3).unwrap();
        assert_eq!(port.read(), Ok(ACK));
        port.write(40).unwrap();
        assert_eq!(port.read(), Ok(ACK));
        // And says so in its status: scaling 1:1, resolution 4 counts a millimetre, 40 samples a second.
        port.write(0xe9).unwrap();
        assert_eq!(port.read(), Ok(ACK));
        assert_eq!(port.read().map(|status| status & 0x70), Ok(0));
        assert_eq!(port.read(), Ok(2));
        assert_eq!(port.read(), Ok(40));
        assert_eq!(port.read(), Err(Ps2Error::Timeout));
        // Nothing of it went to the keyboard's port.
        assert_eq!(first().read(), Err(Ps2Error::Timeout));
    }

    fn a_keys_codes_reach_a_callback_as_the_keyboard_sent_them() {
        first().config(Some((hear, 7))).unwrap();
        press("a");
        // Set 2's make and break of A. Set 1's, which is what the controller makes of them unless it's told not
        // to, are 1e and 9e.
        assert_eq!(heard::<3>(), [0x1c, 0xf0, 0x1c]);
        assert_eq!(ARGUMENT.load(Ordering::Relaxed), 7);
        press("up");
        assert_eq!(heard::<5>(), [0xe0, 0x75, 0xe0, 0xf0, 0x75]);
        // With a callback there's nothing for a reader.
        assert_eq!(first().read(), Err(Ps2Error::Timeout));
    }

    fn an_answer_goes_to_the_callback_too() {
        first().write(0xee).unwrap();
        assert_eq!(heard::<1>(), [0xee]);
    }

    fn a_port_held_off_keeps_its_bytes_until_it_is_let_go() {
        first().disable_callback().unwrap();
        press("b");
        quiet_for(100);
        first().enable_callback().unwrap();
        assert_eq!(heard::<3>(), [0x32, 0xf0, 0x32]);
    }

    fn with_the_callback_taken_away_bytes_wait_for_a_reader() {
        first().config(None).unwrap();
        press("a");
        let port = first();
        let until = time::uptime_millis() + 5_000;
        let mut bytes = [0; 3];
        for byte in &mut bytes {
            *byte = loop {
                match port.read() {
                    Ok(byte) => break byte,
                    Err(Ps2Error::Timeout) => assert!(time::uptime_millis() < until, "the key never came"),
                    Err(error) => panic!("{error:?}"),
                }
            };
        }
        assert_eq!(bytes, [0x1c, 0xf0, 0x1c]);
        assert_eq!(COUNT.load(Ordering::Acquire), 0);
    }
}

hermes::ktest_main!("ps2_ports");
