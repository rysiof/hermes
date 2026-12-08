//! The BCM2711's GPIO under QEMU's model of it, `bcm2838_gpio`, on `rpi_4b`.
//!
//! What an output drives is held to the lines QEMU's model raises and lowers outside the machine, which the test
//! bench watches by qtest's `irq_intercept_out`, a bit each from GPIO 0: so a pin made an output and driven is
//! seen driven by someone who isn't the image. The driver sets a pin's latch before making it an output, so that
//! the silicon never drives another level on the way; QEMU's model drives its line only as the latch changes while
//! it's an output, so a new output's first level isn't seen outside: each case changes it after. QEMU's model has no inputs, so GPLEV only reads back what was
//! latched, and none of the detect registers, so there are no interrupts to test: those are `Unsupported`.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use hermes::gpio::{self, GpioError, GpioPort, PinConfig, PinInterrupt, Pull};
use hermes::test::bench;

/// A bank, with the bench watching the lines before anything's driven, as QEMU only tells it of changes.
fn bank(name: &str) -> &'static (dyn GpioPort + Sync) {
    static WATCHING: AtomicBool = AtomicBool::new(false);
    if !WATCHING.swap(true, SeqCst) {
        assert_eq!(outside(), 0, "nothing's driven yet");
    }
    gpio::get(name).expect("it should have started")
}

/// The block's output lines as QEMU has them, GPIO 0 as bit 0.
fn outside() -> u64 {
    static LINES: AtomicU64 = AtomicU64::new(0);
    bench(
        "outputs",
        format_args!("{:#x} {{type:bcm2838-gpio}}", (&raw const LINES) as usize),
    );
    LINES.load(SeqCst)
}

hermes::ktest! {
    fn the_banks_are_found_with_their_pins() {
        assert_eq!(bank("gpio0").pin_count(), 28);
        assert_eq!(bank("gpio1").pin_count(), 18);
        assert_eq!(bank("gpio0").configure(28, PinConfig::input()), Err(GpioError::InvalidPin));
    }

    fn outputs_drive_their_lines_outside() {
        let port = bank("gpio0");
        port.configure(4, PinConfig::output(false)).unwrap();
        port.configure(5, PinConfig::output(false)).unwrap();
        port.set(4, true).unwrap();
        assert!(port.get(4).unwrap());
        assert!(!port.get(5).unwrap());
        assert_eq!(outside() & 0b11 << 4, 1 << 4);
        port.set(5, true).unwrap();
        port.set(4, false).unwrap();
        assert_eq!(outside() & 0b11 << 4, 1 << 5, "a pin going low mustn't take its neighbour with it");
        port.toggle(4).unwrap();
        port.toggle(5).unwrap();
        assert!(port.get(4).unwrap());
        assert!(!port.get(5).unwrap());
        assert_eq!(outside() & 0b11 << 4, 1 << 4);
        port.set(4, false).unwrap();
        assert_eq!(port.set(6, true), Err(GpioError::NotOutput));
    }

    fn active_low_is_low_outside() {
        let port = bank("gpio0");
        port.configure(7, PinConfig::output(true).active_low()).unwrap();
        port.set(7, false).unwrap();
        assert_eq!(outside() & 1 << 7, 1 << 7);
        port.set(7, true).unwrap();
        assert_eq!(outside() & 1 << 7, 0);
        assert!(port.get(7).unwrap());
    }

    // The second bank's pins are the block's from 28: GPIO 30 in the first set and clear registers and the fourth
    // function select, and GPIO 34 and 45 in the second ones.
    fn the_second_bank_from_its_first_pin() {
        let port = bank("gpio1");
        for pin in [2, 6, 17] {
            port.configure(pin, PinConfig::output(false)).unwrap();
            port.set(pin, true).unwrap();
        }
        assert_eq!(outside() >> 28, 1 << 2 | 1 << 6 | 1 << 17);
        port.set(6, false).unwrap();
        assert_eq!(outside() >> 28, 1 << 2 | 1 << 17);
        for pin in [2, 17] {
            port.set(pin, false).unwrap();
        }
        assert_eq!(outside() >> 28, 0);
    }

    fn pulls_are_taken_and_interrupts_refused() {
        let port = bank("gpio0");
        port.configure(8, PinConfig::input().pull(Pull::Up)).unwrap();
        port.configure(9, PinConfig::input().pull(Pull::Down)).unwrap();
        assert_eq!(port.interrupt_configure(8, PinInterrupt::EdgeBoth), Err(GpioError::Unsupported));
        port.interrupt_configure(8, PinInterrupt::Disabled).unwrap();
    }
}

hermes::ktest_main!("bcm2711_gpio");
