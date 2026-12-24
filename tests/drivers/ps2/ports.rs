//! q35's 8042 through the `ps2` class alone, with no driver for what's on its ports: bytes written to QEMU's
//! keyboard and mouse and their answers read, and a key's scan codes given to a callback as the keyboard sent
//! them.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use hermes::irq;
use hermes::ps2::{self, Ps2Error, Ps2Ref};
use hermes::time;
use hermes_drivers::ps2::i8042::soc_i8042_60 as controller;
use hermes_dt::labels::ps2 as node;

const ACK: u8 = 0xfa;

fn first() -> Ps2Ref {
    ps2::get("ps2_kbd").expect("the first port should have started")
}

fn second() -> Ps2Ref {
    ps2::get("ps2_aux").expect("the second port should have started")
}

static HEARD: [AtomicU8; 64] = [const { AtomicU8::new(0) }; 64];
/// Places in `HEARD` taken, and places filled: a place is taken in one step, so that a second byte handed over
/// in the middle of the first would show, and not be written over it.
static TAKEN: AtomicUsize = AtomicUsize::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ARGUMENT: AtomicUsize = AtomicUsize::new(0);
static INSIDE: AtomicBool = AtomicBool::new(false);
static TWICE_AT_ONCE: AtomicBool = AtomicBool::new(false);

fn hear(arg: usize, byte: u8) {
    if INSIDE.swap(true, Ordering::AcqRel) {
        TWICE_AT_ONCE.store(true, Ordering::Relaxed);
    }
    ARGUMENT.store(arg, Ordering::Relaxed);
    if let Some(place) = HEARD.get(TAKEN.fetch_add(1, Ordering::Relaxed)) {
        place.store(byte, Ordering::Relaxed);
        COUNT.fetch_add(1, Ordering::Release);
    }
    INSIDE.store(false, Ordering::Release);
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
    TAKEN.store(0, Ordering::Release);
    assert!(
        !TWICE_AT_ONCE.load(Ordering::Relaxed),
        "called again before it had returned"
    );
    bytes
}

/// The keyboard's line, off until its callback has had a byte: so that byte's taken by a thread.
static LINE_OFF: AtomicBool = AtomicBool::new(false);
static FIRST_WAS_A_THREADS: AtomicBool = AtomicBool::new(false);
static SOFT_RAN: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn on_soft() {
    SOFT_RAN.store(true, Ordering::Release);
}

/// As `hear`, letting the keyboard interrupt again from its first byte on, and trying whether an interrupt of
/// any kind gets in while it runs.
fn hear_and_let_it_interrupt(arg: usize, byte: u8) {
    if LINE_OFF.swap(false, Ordering::AcqRel) {
        FIRST_WAS_A_THREADS.store(!irq::in_isr(), Ordering::Relaxed);
        irq::raise_soft();
        time::busy_wait_us(1_000);
        INTERRUPTED.store(SOFT_RAN.load(Ordering::Acquire), Ordering::Relaxed);
        irq::connect(KEYBOARD_LINE, KEYBOARD_PRIORITY, controller::on_interrupt).unwrap();
    }
    hear(arg, byte);
}

/// What a callback was told when it read the other port, the first time and the second: a byte, with a bit
/// above it, `BUSY`, or `OTHERWISE`.
static READ: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
const BYTE: usize = 0x100;
const BUSY: usize = 1;
const OTHERWISE: usize = 2;

fn hear_and_read(arg: usize, byte: u8) {
    if COUNT.load(Ordering::Relaxed) == 0 {
        for told in &READ {
            let what = match second().read() {
                Ok(byte) => BYTE | usize::from(byte),
                Err(Ps2Error::Busy) => BUSY,
                Err(_) => OTHERWISE,
            };
            told.store(what, Ordering::Relaxed);
        }
    }
    hear(arg, byte);
}

const KEYBOARD_LINE: u32 = node::IRQ;
const KEYBOARD_PRIORITY: u8 = node::IRQ_PRIORITY;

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

    fn a_threads_bytes_and_an_interrupts_reach_the_callback_in_order() {
        // The first byte of a key's three is taken by a thread, reading the other port with the keyboard's line
        // off. From then on it's on, and taking the second byte, the F0, raises it for the third: an interrupt
        // that got in before the F0 was handed over would bring the 1C that goes after it.
        irq::connect(irq::SOFT_LINE, KEYBOARD_PRIORITY, on_soft).unwrap();
        irq::disconnect(KEYBOARD_LINE);
        first().config(Some((hear_and_let_it_interrupt, 7))).unwrap();
        LINE_OFF.store(true, Ordering::Release);
        press("a");
        quiet_for(100);
        assert_eq!(second().read(), Err(Ps2Error::Timeout));
        assert_eq!(heard::<3>(), [0x1c, 0xf0, 0x1c]);
        assert!(FIRST_WAS_A_THREADS.load(Ordering::Relaxed));
        // Nor can anything else keep it waiting, handing a byte over from a thread as it would from the interrupt.
        assert!(!INTERRUPTED.load(Ordering::Relaxed), "interrupts were let in");
        assert!(SOFT_RAN.load(Ordering::Acquire), "and it should have been one that comes");
        irq::disconnect(irq::SOFT_LINE);
        // The line's as it was.
        press("up");
        assert_eq!(heard::<5>(), [0xe0, 0x75, 0xe0, 0xf0, 0x75]);
    }

    fn a_callback_that_reads_gets_what_is_there_and_isnt_kept_waiting() {
        second().config(None).unwrap();
        // Scaling 1:1, which the mouse acknowledges, and its interrupt puts that by for a reader.
        second().write(0xe6).unwrap();
        quiet_for(100);
        first().config(Some((hear_and_read, 7))).unwrap();
        press("a");
        assert_eq!(heard::<3>(), [0x1c, 0xf0, 0x1c]);
        assert_eq!(READ[0].load(Ordering::Relaxed), BYTE | usize::from(ACK));
        assert_eq!(READ[1].load(Ordering::Relaxed), BUSY);
        // Out of a callback there's time to wait for one.
        assert_eq!(second().read(), Err(Ps2Error::Timeout));
        second().write(0xe6).unwrap();
        assert_eq!(second().read(), Ok(ACK));
    }

    fn an_answer_goes_to_the_callback_too() {
        first().config(Some((hear, 7))).unwrap();
        first().write(0xee).unwrap();
        assert_eq!(heard::<1>(), [0xee]);
    }

    fn a_port_held_off_keeps_its_bytes_until_it_is_let_go() {
        first().config(Some((hear, 7))).unwrap();
        first().disable_callback().unwrap();
        press("b");
        quiet_for(100);
        first().enable_callback().unwrap();
        assert_eq!(heard::<3>(), [0x32, 0xf0, 0x32]);
    }

    fn what_was_waiting_for_a_reader_is_a_new_callbacks_at_once() {
        first().config(None).unwrap();
        press("a");
        quiet_for(100);
        // By now its three bytes have been taken from the controller, and nothing more's going to interrupt.
        first().config(Some((hear, 7))).unwrap();
        assert_eq!(COUNT.load(Ordering::Acquire), 3);
        assert_eq!(heard::<3>(), [0x1c, 0xf0, 0x1c]);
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
