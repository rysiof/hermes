//! The nRF51's GPIO under QEMU's model of it, `nrf51_gpio`, on the micro:bit.
//!
//! What an output drives is held to the lines QEMU's model raises and lowers outside the machine, which the bench
//! watches by qtest's `irq_intercept_out` on the SoC, to which the model passes them, a bit each from pin 0. An
//! input is moved from outside by qtest's `set_irq_in` on the same, and let go by -1; QEMU's IN is what's driven
//! outside, or else the pin's own output, or else its pull, which QEMU also shows outside as the pin's level. A
//! line let go reads as raised, as qtest reports -1, so no case lets go of an output. There's no GPIOTE in QEMU,
//! so there are no interrupts to test: they're `Unsupported`.
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use hermes::gpio::{self, GpioError, GpioPort, PinConfig, PinInterrupt, Pull};
use hermes::test::bench;

/// The port, with the bench watching the lines before anything's driven, as QEMU only tells it of changes.
fn port() -> &'static (dyn GpioPort + Sync) {
    // SAFETY: only the test thread touches it.
    let watching = unsafe { &mut *LINES.1.get() };
    if !*watching {
        *watching = true;
        assert_eq!(outside(), 0, "nothing's driven yet");
    }
    gpio::get("gpio0").expect("it should have started")
}

/// For the bench to write the lines in, and whether it's been asked yet: the M0 has no 64-bit atomics, nor swaps.
struct Lines(UnsafeCell<[u8; 8]>, UnsafeCell<bool>);
// SAFETY: only the test thread and the bench touch them, one after the other.
unsafe impl Sync for Lines {}
static LINES: Lines = Lines(UnsafeCell::new([0; 8]), UnsafeCell::new(false));

/// The port's lines as QEMU drives them, pin 0 as bit 0.
fn outside() -> u64 {
    let address = LINES.0.get();
    bench("outputs", format_args!("{:#x} /machine/nrf51", address as usize));
    // SAFETY: the bench has finished, and as a read of memory it may have changed, it's volatile.
    u64::from_le_bytes(unsafe { address.read_volatile() })
}

/// Drives an input from outside the machine: 1 or 0, or -1 to let go of it.
fn drive(pin: u8, level: i8) {
    bench(
        "qtest",
        format_args!("set_irq_in /machine/nrf51 unnamed-gpio-in {} {}", pin, level),
    );
}

hermes::ktest! {
    fn the_port_has_its_pins() {
        assert_eq!(port().pin_count(), 32);
        assert_eq!(port().configure(32, PinConfig::input()), Err(GpioError::InvalidPin));
    }

    fn outputs_drive_their_lines_outside() {
        let port = port();
        port.configure(4, PinConfig::output(false)).unwrap();
        port.configure(5, PinConfig::output(false)).unwrap();
        assert_eq!(outside() & 0b11 << 4, 0);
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

    // A new output's level is the one asked for from the start: QEMU would show the old one outside otherwise.
    fn a_new_output_starts_at_its_level() {
        let port = port();
        port.configure(12, PinConfig::output(true)).unwrap();
        assert_eq!(outside() & 1 << 12, 1 << 12);
        port.configure(13, PinConfig::output(false)).unwrap();
        assert_eq!(outside() & 1 << 13, 0);
        port.configure(12, PinConfig::output(false)).unwrap();
        assert_eq!(outside() & 1 << 12, 0);
    }

    fn active_low_is_low_outside() {
        let port = port();
        port.configure(7, PinConfig::output(true).active_low()).unwrap();
        assert_eq!(outside() & 1 << 7, 0);
        port.set(7, false).unwrap();
        assert_eq!(outside() & 1 << 7, 1 << 7);
        assert!(!port.get(7).unwrap());
        port.set(7, true).unwrap();
        assert_eq!(outside() & 1 << 7, 0);
        assert!(port.get(7).unwrap());
    }

    fn inputs_read_what_drives_them() {
        let port = port();
        port.configure(20, PinConfig::input()).unwrap();
        drive(20, 1);
        assert!(port.get(20).unwrap());
        drive(20, 0);
        assert!(!port.get(20).unwrap());
        port.configure(21, PinConfig::input().active_low()).unwrap();
        drive(21, 0);
        assert!(port.get(21).unwrap());
        drive(21, 1);
        assert!(!port.get(21).unwrap());
        drive(20, -1);
        drive(21, -1);
    }

    // Let go of, an input reads its pull, which QEMU also shows outside as the pin's level.
    fn a_pull_holds_an_input_nothing_drives() {
        let port = port();
        port.configure(24, PinConfig::input().pull(Pull::Up)).unwrap();
        port.configure(25, PinConfig::input().pull(Pull::Down)).unwrap();
        drive(24, 0);
        drive(25, 1);
        assert!(!port.get(24).unwrap());
        assert!(port.get(25).unwrap());
        drive(24, -1);
        drive(25, -1);
        assert!(port.get(24).unwrap());
        assert!(!port.get(25).unwrap());
        assert_eq!(outside() >> 24 & 0b11, 0b01);
    }

    fn interrupts_are_refused() {
        let port = port();
        port.configure(26, PinConfig::input()).unwrap();
        assert_eq!(port.interrupt_configure(26, PinInterrupt::EdgeToActive), Err(GpioError::Unsupported));
        assert_eq!(port.interrupt_configure(26, PinInterrupt::LevelActive), Err(GpioError::Unsupported));
        port.interrupt_configure(26, PinInterrupt::Disabled).unwrap();
    }
}

hermes::ktest_main!("nrf_gpio");
