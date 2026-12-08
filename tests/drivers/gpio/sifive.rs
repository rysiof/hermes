//! SiFive's GPIO under QEMU's model of it, on `sifive_e` and `sifive_u`.
//!
//! What an output drives reads back from VALUE, which QEMU works out from PORT, OUTPUT_EN and INPUT_EN as its
//! `update_state` has it, not a register echoed. An input is moved from outside the machine by the test bench,
//! through qtest's `set_irq_in` on the input lines the machine passes up to its SoC, and let go by -1; each edge
//! or level it makes comes through the PLIC on that pin's line of its own. Nothing here sleeps: each case waits a
//! bounded time for what it wants, or for what it mustn't get.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::gpio::{self, GpioError, GpioPort, PinConfig, PinInterrupt, Pull};
use hermes::test::bench;
use hermes::{Arch, Cpu};
use hermes_dt::labels::gpio0 as node;

/// The PLIC line of `pin`, the node's first and on.
fn line(pin: u8) -> u32 {
    node::IRQ + u32::from(pin)
}

/// Every line a test uses: no interrupt on any came to nothing, as one would if another pin's handler had taken it.
fn no_line_found_nothing() {
    for pin in 0..4 {
        assert_eq!(
            hermes::irq::unclaimed_count(line(pin)),
            0,
            "pin {pin}'s line was claimed with nothing pending"
        );
    }
    assert_eq!(
        SHARED_DELIVERIES.load(SeqCst),
        0,
        "a line delivered another pin's interrupt"
    );
}

/// Long enough for an interrupt that was coming, by QEMU's real time.
const QUIET_MS: u64 = 20;
const PATIENCE_MS: u64 = 3000;

fn port() -> &'static (dyn GpioPort + Sync) {
    gpio::get("gpio0").expect("it should have started")
}

/// Drives an input from outside the machine: 1 or 0, or -1 to let go of it.
fn drive(pin: u8, level: i8) {
    bench(
        "qtest",
        format_args!("set_irq_in /machine/soc unnamed-gpio-in {} {}", pin, level),
    );
}

static HITS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// Deliveries that named more than one pin, which a line of its own each never should.
static SHARED_DELIVERIES: AtomicU32 = AtomicU32::new(0);

fn count(pins: u32, _arg: usize) {
    if pins.count_ones() != 1 {
        SHARED_DELIVERIES.fetch_add(1, SeqCst);
    }
    for (pin, hits) in HITS.iter().enumerate() {
        if pins & 1 << pin != 0 {
            hits.fetch_add(1, SeqCst);
        }
    }
}

fn hits(pin: u8) -> u32 {
    HITS[pin as usize].load(SeqCst)
}

fn wait_for_hits(pin: u8, wanted: u32) {
    let deadline = hermes::time::uptime_millis() + PATIENCE_MS;
    while hits(pin) < wanted {
        assert!(
            hermes::time::uptime_millis() < deadline,
            "pin {pin} only got {} of {wanted}",
            hits(pin)
        );
        core::hint::spin_loop();
    }
}

fn quiet() {
    let end = hermes::time::uptime_millis() + QUIET_MS;
    while hermes::time::uptime_millis() < end {
        core::hint::spin_loop();
    }
}

/// Stops a level from interrupting for ever, from its own callback.
fn stop_level(pins: u32, _arg: usize) {
    count(pins, 0);
    for pin in 0..4 {
        if pins & 1 << pin != 0 {
            port().interrupt_configure(pin, PinInterrupt::Disabled).unwrap();
        }
    }
}

hermes::ktest! {
    fn it_is_found_with_its_pins() {
        assert!(hermes::device::get("gpio0").unwrap().is_ready());
        assert!(port().pin_count() == 16 || port().pin_count() == 32);
        assert_eq!(port().configure(port().pin_count(), PinConfig::input()), Err(GpioError::InvalidPin));
    }

    fn what_an_output_drives_reads_back_through_the_model() {
        let port = port();
        port.configure(4, PinConfig::output(true)).unwrap();
        port.configure(5, PinConfig::output(false)).unwrap();
        assert!(port.get(4).unwrap());
        assert!(!port.get(5).unwrap());
        port.set(5, true).unwrap();
        port.set(4, false).unwrap();
        assert!(!port.get(4).unwrap());
        assert!(port.get(5).unwrap(), "a pin going low mustn't take its neighbour with it");
        port.toggle(4).unwrap();
        port.toggle(5).unwrap();
        assert!(port.get(4).unwrap());
        assert!(!port.get(5).unwrap());
        assert_eq!(port.set(6, true), Err(GpioError::NotOutput));
    }

    fn active_low_is_low_on_the_line() {
        let port = port();
        port.configure(6, PinConfig::output(true).active_low()).unwrap();
        assert!(port.get(6).unwrap());
        // The line as an input sees it, once the output's off: low, as nothing else drives it.
        port.configure(6, PinConfig::input()).unwrap();
        assert!(!port.get(6).unwrap());
    }

    fn an_input_takes_its_pull_up_and_what_drives_it() {
        let port = port();
        port.configure(7, PinConfig::input().pull(Pull::Up)).unwrap();
        assert!(port.get(7).unwrap(), "pulled up, with nothing driving");
        drive(7, 0);
        assert!(!port.get(7).unwrap());
        drive(7, 1);
        assert!(port.get(7).unwrap());
        drive(7, -1);
        port.configure(7, PinConfig::input()).unwrap();
        assert!(!port.get(7).unwrap(), "let go, and no pull-up");
        assert_eq!(port.configure(7, PinConfig::input().pull(Pull::Down)), Err(GpioError::Unsupported));
    }

    fn rising_and_falling_edges_interrupt_on_their_own_lines() {
        let port = port();
        drive(0, 0);
        drive(1, 0);
        port.configure(0, PinConfig::input()).unwrap();
        port.configure(1, PinConfig::input()).unwrap();
        let id = port.add_callback(0b11, count, 0).unwrap();
        port.interrupt_configure(0, PinInterrupt::EdgeToActive).unwrap();
        port.interrupt_configure(1, PinInterrupt::EdgeToInactive).unwrap();
        drive(0, 1);
        wait_for_hits(0, 1);
        drive(1, 1);
        quiet();
        assert_eq!(hits(1), 0, "a rising edge on a pin watching for falling ones");
        drive(1, 0);
        wait_for_hits(1, 1);
        drive(0, 0);
        quiet();
        assert_eq!((hits(0), hits(1)), (1, 1));
        port.interrupt_configure(0, PinInterrupt::EdgeBoth).unwrap();
        drive(0, 1);
        wait_for_hits(0, 2);
        drive(0, 0);
        wait_for_hits(0, 3);
        port.interrupt_configure(0, PinInterrupt::Disabled).unwrap();
        port.interrupt_configure(1, PinInterrupt::Disabled).unwrap();
        drive(0, 1);
        drive(1, 1);
        quiet();
        assert_eq!((hits(0), hits(1)), (3, 1), "disabled, and still interrupting");
        port.remove_callback(id).unwrap();
        no_line_found_nothing();
    }

    // Both pins' edges pending at once, with interrupts masked while they're made: each line takes only its own pin,
    // so neither is claimed with nothing pending, and neither delivers the other's.
    fn two_pins_at_once_each_on_its_own_line() {
        let port = port();
        drive(0, 0);
        drive(1, 0);
        port.configure(0, PinConfig::input()).unwrap();
        port.configure(1, PinConfig::input()).unwrap();
        let id = port.add_callback(0b11, count, 0).unwrap();
        port.interrupt_configure(0, PinInterrupt::EdgeToActive).unwrap();
        port.interrupt_configure(1, PinInterrupt::EdgeToActive).unwrap();
        let (zero, one) = (hits(0), hits(1));
        let key = Cpu::irq_lock();
        drive(0, 1);
        drive(1, 1);
        Cpu::irq_unlock(key);
        wait_for_hits(0, zero + 1);
        wait_for_hits(1, one + 1);
        quiet();
        assert_eq!((hits(0), hits(1)), (zero + 1, one + 1));
        port.interrupt_configure(0, PinInterrupt::Disabled).unwrap();
        port.interrupt_configure(1, PinInterrupt::Disabled).unwrap();
        port.remove_callback(id).unwrap();
        no_line_found_nothing();
    }

    fn an_active_low_edge_is_the_line_falling() {
        let port = port();
        drive(2, 1);
        port.configure(2, PinConfig::input().active_low()).unwrap();
        let id = port.add_callback(1 << 2, count, 0).unwrap();
        port.interrupt_configure(2, PinInterrupt::EdgeToActive).unwrap();
        drive(2, 0);
        wait_for_hits(2, 1);
        drive(2, 1);
        quiet();
        assert_eq!(hits(2), 1);
        port.interrupt_configure(2, PinInterrupt::Disabled).unwrap();
        port.remove_callback(id).unwrap();
    }

    fn a_level_interrupts_while_its_there() {
        let port = port();
        drive(3, 0);
        port.configure(3, PinConfig::input()).unwrap();
        let id = port.add_callback(1 << 3, stop_level, 0).unwrap();
        port.interrupt_configure(3, PinInterrupt::LevelActive).unwrap();
        quiet();
        assert_eq!(hits(3), 0, "low, and watching for high");
        drive(3, 1);
        wait_for_hits(3, 1);
        port.interrupt_configure(3, PinInterrupt::LevelInactive).unwrap();
        quiet();
        assert_eq!(hits(3), 1, "high, and watching for low");
        drive(3, 0);
        wait_for_hits(3, 2);
        port.remove_callback(id).unwrap();
    }

    fn a_pin_without_a_line_cant_interrupt() {
        assert_eq!(port().interrupt_configure(10, PinInterrupt::EdgeBoth), Err(GpioError::Unsupported));
        port().interrupt_configure(10, PinInterrupt::Disabled).unwrap();
    }
}

hermes::ktest_main!("sifive_gpio");
