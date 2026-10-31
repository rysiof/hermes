//! The LEDs and buttons of an MPS2 board, under QEMU's model of its FPGA. QEMU only remembers what the
//! LEDs were set to, and reports every button as up, so that's as far as it can be seen to work.
#![no_std]
#![no_main]

use hermes::gpio::{self, GpioError, GpioPort, PinConfig, PinInterrupt};
use hermes_dt::labels::fpgaio_led as led_node;

fn leds() -> &'static (dyn GpioPort + Sync) {
    gpio::get("fpgaio_led").expect("it should have started")
}

fn buttons() -> &'static (dyn GpioPort + Sync) {
    gpio::get("fpgaio_button").expect("it should have started")
}

fn led_register() -> u32 {
    // SAFETY: the device's own register, and reading it has no effect.
    unsafe { (led_node::REG_ADDR as *const u32).read_volatile() }
}

hermes::ktest! {
    fn each_led_gets_its_own_bit_in_the_model() {
        let leds = leds();
        assert_eq!(leds.pin_count(), 2);
        leds.configure(0, PinConfig::output(false)).unwrap();
        leds.configure(1, PinConfig::output(false)).unwrap();
        assert_eq!(led_register(), 0);
        leds.set(0, true).unwrap();
        assert_eq!(led_register(), 0b01);
        leds.set(1, true).unwrap();
        assert_eq!(led_register(), 0b11);
        leds.set(0, false).unwrap();
        assert_eq!(led_register(), 0b10);
        leds.toggle(0).unwrap();
        assert_eq!(led_register(), 0b11);
        leds.toggle(1).unwrap();
        assert_eq!(led_register(), 0b01);
        assert!(leds.get(0).unwrap());
        assert!(!leds.get(1).unwrap());
        leds.set(0, false).unwrap();
    }

    fn an_led_can_be_active_low() {
        let leds = leds();
        leds.configure(1, PinConfig::output(true).active_low()).unwrap();
        assert_eq!(led_register() & 0b10, 0);
        assert!(leds.get(1).unwrap());
        leds.set(1, false).unwrap();
        assert_eq!(led_register() & 0b10, 0b10);
        leds.configure(1, PinConfig::output(false)).unwrap();
    }

    fn nothing_past_the_end_and_nothing_it_cannot_do() {
        let leds = leds();
        assert_eq!(leds.configure(2, PinConfig::output(false)), Err(GpioError::InvalidPin));
        assert_eq!(leds.configure(0, PinConfig::input()), Err(GpioError::Unsupported));
        assert_eq!(leds.interrupt_configure(0, PinInterrupt::EdgeBoth), Err(GpioError::Unsupported));
        assert_eq!(leds.add_callback(1, |_, _| {}, 0).err(), Some(GpioError::Unsupported));
    }

    fn buttons_read_as_up_as_nothing_can_press_them_here() {
        let buttons = buttons();
        assert_eq!(buttons.pin_count(), 2);
        assert_eq!(buttons.configure(0, PinConfig::output(false)), Err(GpioError::Unsupported));
        buttons.configure(0, PinConfig::input()).unwrap();
        assert!(!buttons.get(0).unwrap());
        assert_eq!(buttons.set(0, true), Err(GpioError::NotOutput));
    }
}

hermes::ktest_main!("gpio_fpgaio");
