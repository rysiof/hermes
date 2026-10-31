//! The PL061, under QEMU's model of it on `virt`.
//!
//! An image can set its pins as outputs and read them back, but it takes something outside the machine
//! to move an input. So the test bench does that here, through qtest's `set_irq_in`, which is the
//! same call the model's `gpio-key` makes. The power button really is wired to pin 3, by the machine,
//! so that's pressed through QEMU's monitor. There's no sleeping here that a wrong interrupt could hide
//! in: each case waits for what it wants, or a bounded time for what it mustn't get.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::gpio::{self, GpioError, GpioPort, PinConfig, PinInterrupt, Pull};
use hermes::irq::IrqClaim;
use hermes::test::bench;
use hermes_dt::labels::gpio0 as node;

const BUTTON: u8 = 3;
/// Well past where a level or an edge that was coming would have come, by QEMU's real time.
const QUIET_MS: u64 = 20;
const PATIENCE_MS: u64 = 3000;

fn port() -> &'static (dyn GpioPort + Sync) {
    gpio::get("gpio0").expect("it should have started")
}

/// Moves an input line from outside the machine.
fn drive(pin: u8, high: bool) {
    bench(
        "qtest",
        format_args!("set_irq_in {{type:pl061}} unnamed-gpio-in {} {}", pin, u8::from(high)),
    );
}

static HITS: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
static CALLS: AtomicU32 = AtomicU32::new(0);

fn count(pins: u32, _arg: usize) {
    CALLS.fetch_add(1, SeqCst);
    for (pin, hits) in HITS.iter().enumerate() {
        if pins & 1 << pin != 0 {
            hits.fetch_add(1, SeqCst);
        }
    }
}

static PIN_4_ONLY_CALLS: AtomicU32 = AtomicU32::new(0);

fn count_for_pin_4_only(_pins: u32, _arg: usize) {
    PIN_4_ONLY_CALLS.fetch_add(1, SeqCst);
}

fn hits(pin: u8) -> u32 {
    HITS[pin as usize].load(SeqCst)
}

/// Waits for a pin to have interrupted this many times.
fn wait_for_hits(pin: u8, wanted: u32) {
    let deadline = hermes::time::uptime_millis() + PATIENCE_MS;
    while hits(pin) < wanted {
        assert!(
            hermes::time::uptime_millis() < deadline,
            "pin {} only got {} of {}",
            pin,
            hits(pin),
            wanted
        );
        hermes::thread::sleep(1);
    }
}

fn watching(pin: u8, mode: PinInterrupt, active_low: bool, body: impl FnOnce()) {
    let port = port();
    let config = if active_low {
        PinConfig::input().active_low()
    } else {
        PinConfig::input()
    };
    port.configure(pin, config).unwrap();
    let id = port.add_callback(1 << pin, count, 0).unwrap();
    port.interrupt_configure(pin, mode).unwrap();
    body();
    port.interrupt_configure(pin, PinInterrupt::Disabled).unwrap();
    port.remove_callback(id).unwrap();
}

static OTHER_CLIENT_SAW: AtomicUsize = AtomicUsize::new(0);

/// Someone else on the line, which there's nobody to be for real on this machine. It's told about every
/// interrupt on the line, and says each isn't its own.
fn other_client(_arg: usize) -> IrqClaim {
    OTHER_CLIENT_SAW.fetch_add(1, SeqCst);
    IrqClaim::NotMine
}

hermes::irq_connect_shared!(hermes_dt::labels::gpio0, other_client, 0);

static LEVEL_RUNS: AtomicU32 = AtomicU32::new(0);

/// A level keeps on interrupting, and this makes it stop, so that the storm guard doesn't step in.
fn stop_level(pins: u32, _arg: usize) {
    LEVEL_RUNS.fetch_add(1, SeqCst);
    for pin in 0..8 {
        if pins & 1 << pin != 0 {
            port().interrupt_configure(pin, PinInterrupt::Disabled).unwrap();
        }
    }
}

static LEVEL_AGAIN_RUNS: AtomicU32 = AtomicU32::new(0);

/// As above, only not at once, so that the level has to come back at least once for it to get here.
fn stop_level_on_third_time(pins: u32, _arg: usize) {
    if LEVEL_AGAIN_RUNS.fetch_add(1, SeqCst) == 2 {
        stop_level(pins, 0);
    }
}

hermes::ktest! {
    fn it_is_found_and_its_id_checked_out() {
        assert!(hermes::device::get("gpio0").unwrap().is_ready());
        assert_eq!(port().pin_count(), 8);
    }

    fn what_an_output_is_driven_to_reads_back() {
        let port = port();
        port.configure(0, PinConfig::output(true)).unwrap();
        assert!(port.get(0).unwrap());
        port.configure(1, PinConfig::output(false)).unwrap();
        assert!(!port.get(1).unwrap());
        assert!(port.get(0).unwrap(), "a pin going low mustn't take its neighbour with it");
        port.set(1, true).unwrap();
        port.set(0, false).unwrap();
        assert!(!port.get(0).unwrap());
        assert!(port.get(1).unwrap(), "nor a pin going low its other neighbour");
        port.toggle(0).unwrap();
        assert!(port.get(0).unwrap());
        port.toggle(1).unwrap();
        assert!(!port.get(1).unwrap());
    }

    fn active_low_reads_inverted_on_a_real_register() {
        let port = port();
        port.configure(2, PinConfig::output(true).active_low()).unwrap();
        assert!(port.get(2).unwrap());
        // SAFETY: only the data register, masked to this pin, and only reading it.
        let line = unsafe { ((node::REG_ADDR + ((1 << 2) << 2)) as *const u32).read_volatile() };
        assert_eq!(line, 0, "active means low on the line");
    }

    fn an_input_sees_what_is_on_the_line() {
        let port = port();
        port.configure(4, PinConfig::input()).unwrap();
        drive(4, true);
        assert!(port.get(4).unwrap());
        drive(4, false);
        assert!(!port.get(4).unwrap());
    }

    fn what_it_cannot_do_is_refused() {
        let port = port();
        port.configure(5, PinConfig::input()).unwrap();
        assert_eq!(port.set(5, true), Err(GpioError::NotOutput));
        assert_eq!(port.toggle(5), Err(GpioError::NotOutput));
        assert_eq!(port.configure(8, PinConfig::input()), Err(GpioError::InvalidPin));
        assert_eq!(port.configure(5, PinConfig::input().pull(Pull::Up)), Err(GpioError::Unsupported));
    }

    fn a_rising_edge_interrupts_and_the_falling_one_does_not() {
        let start = hits(6);
        drive(6, false);
        watching(6, PinInterrupt::EdgeToActive, false, || {
            drive(6, true);
            wait_for_hits(6, start + 1);
            drive(6, false);
            hermes::thread::sleep(QUIET_MS);
            assert_eq!(hits(6), start + 1);
            drive(6, true);
            wait_for_hits(6, start + 2);
            drive(6, false);
        });
    }

    fn a_falling_edge_interrupts_and_the_rising_one_does_not() {
        let start = hits(6);
        drive(6, true);
        watching(6, PinInterrupt::EdgeToInactive, false, || {
            hermes::thread::sleep(QUIET_MS);
            assert_eq!(hits(6), start, "nothing has happened yet");
            drive(6, false);
            wait_for_hits(6, start + 1);
            drive(6, true);
            hermes::thread::sleep(QUIET_MS);
            assert_eq!(hits(6), start + 1);
        });
        drive(6, false);
    }

    fn both_edges_interrupt() {
        let start = hits(7);
        drive(7, false);
        watching(7, PinInterrupt::EdgeBoth, false, || {
            drive(7, true);
            wait_for_hits(7, start + 1);
            drive(7, false);
            wait_for_hits(7, start + 2);
        });
    }

    fn active_low_turns_an_edge_around() {
        let start = hits(7);
        drive(7, true);
        watching(7, PinInterrupt::EdgeToActive, true, || {
            drive(7, false);
            wait_for_hits(7, start + 1);
            drive(7, true);
            hermes::thread::sleep(QUIET_MS);
            assert_eq!(hits(7), start + 1);
        });
        drive(7, false);
    }

    fn an_edge_before_the_interrupt_was_asked_for_does_not_count() {
        let port = port();
        let start = hits(6);
        port.configure(6, PinConfig::input()).unwrap();
        // With the interrupt off, the controller latches the edge all the same, on its reset setting.
        drive(6, true);
        drive(6, false);
        watching(6, PinInterrupt::EdgeBoth, false, || {
            hermes::thread::sleep(QUIET_MS);
            assert_eq!(hits(6), start, "that was before anyone asked");
        });
    }

    fn a_masked_pin_says_nothing() {
        let start = hits(5);
        drive(5, false);
        watching(5, PinInterrupt::EdgeBoth, false, || {
            port().interrupt_configure(5, PinInterrupt::Disabled).unwrap();
            drive(5, true);
            drive(5, false);
            hermes::thread::sleep(QUIET_MS);
            assert_eq!(hits(5), start);
        });
    }

    fn only_the_pin_that_moved_is_reported() {
        let port = port();
        let start4 = hits(4);
        let start5 = hits(5);
        drive(4, false);
        drive(5, false);
        port.configure(4, PinConfig::input()).unwrap();
        port.configure(5, PinConfig::input()).unwrap();
        let id = port.add_callback(1 << 4 | 1 << 5, count, 0).unwrap();
        // This one only asked about the pin that isn't going to move.
        let other = port.add_callback(1 << 4, count_for_pin_4_only, 0).unwrap();
        let others = PIN_4_ONLY_CALLS.load(SeqCst);
        port.interrupt_configure(4, PinInterrupt::EdgeBoth).unwrap();
        port.interrupt_configure(5, PinInterrupt::EdgeBoth).unwrap();
        drive(5, true);
        wait_for_hits(5, start5 + 1);
        assert_eq!(hits(4), start4);
        assert_eq!(PIN_4_ONLY_CALLS.load(SeqCst), others, "told about a pin it never asked about");
        port.interrupt_configure(4, PinInterrupt::Disabled).unwrap();
        port.interrupt_configure(5, PinInterrupt::Disabled).unwrap();
        port.remove_callback(other).unwrap();
        port.remove_callback(id).unwrap();
        drive(5, false);
    }

    fn a_level_interrupts_as_soon_as_it_is_there_with_no_outside_help() {
        // Driven low from in here, then let go, and the model has no pull on an input's register, so
        // that only the image has done anything that could have caused this.
        let port = port();
        let runs = LEVEL_RUNS.load(SeqCst);
        port.configure(1, PinConfig::output(false)).unwrap();
        port.configure(1, PinConfig::input()).unwrap();
        let id = port.add_callback(1 << 1, stop_level, 0).unwrap();
        port.interrupt_configure(1, PinInterrupt::LevelInactive).unwrap();
        let deadline = hermes::time::uptime_millis() + PATIENCE_MS;
        while LEVEL_RUNS.load(SeqCst) == runs {
            assert!(hermes::time::uptime_millis() < deadline, "it never came");
            hermes::thread::sleep(1);
        }
        port.remove_callback(id).unwrap();
    }

    fn a_level_keeps_on_until_it_is_dealt_with() {
        let port = port();
        drive(1, true);
        port.configure(1, PinConfig::input()).unwrap();
        let id = port.add_callback(1 << 1, stop_level_on_third_time, 0).unwrap();
        port.interrupt_configure(1, PinInterrupt::LevelActive).unwrap();
        let deadline = hermes::time::uptime_millis() + PATIENCE_MS;
        while LEVEL_AGAIN_RUNS.load(SeqCst) < 3 {
            assert!(hermes::time::uptime_millis() < deadline, "only {} times", LEVEL_AGAIN_RUNS.load(SeqCst));
            hermes::thread::sleep(1);
        }
        hermes::thread::sleep(QUIET_MS);
        assert_eq!(LEVEL_AGAIN_RUNS.load(SeqCst), 3, "off means off");
        port.remove_callback(id).unwrap();
        drive(1, false);
    }

    fn the_power_button_is_really_on_pin_3() {
        // Nothing but QEMU's own wiring is under test here: the button goes down straight away, and comes
        // back up 100 ms later by itself, each an edge on the real line.
        let start = hits(BUTTON);
        assert!(!port().get(BUTTON).unwrap());
        watching(BUTTON, PinInterrupt::EdgeBoth, false, || {
            bench("monitor", format_args!("system_powerdown"));
            wait_for_hits(BUTTON, start + 2);
            assert!(!port().get(BUTTON).unwrap(), "it should be back up");
        });
    }

    fn everyone_on_a_shared_line_hears_about_each_interrupt() {
        let start = hits(2);
        drive(2, false);
        let others = OTHER_CLIENT_SAW.load(SeqCst);
        watching(2, PinInterrupt::EdgeBoth, false, || {
            drive(2, true);
            wait_for_hits(2, start + 1);
        });
        assert!(OTHER_CLIENT_SAW.load(SeqCst) > others);
        assert_eq!(hermes::irq::unclaimed_count(node::IRQ), 0, "the driver said each was its own");
    }
}

hermes::ktest_main!("gpio_pl061");
