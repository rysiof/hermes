//! LEDs on QEMU's `mps2-fpgaio`, and a shared block of registers, which is the same ones as seen from
//! elsewhere. QEMU's FPGAIO only remembers, so these show what a pin's told, and no light comes on.
#![no_std]
#![no_main]

use hermes::led::{self, LedError};
use hermes::syscon::{self, SysconError};

fn pins() -> u32 {
    syscon::get("syscon0").unwrap().read(0).unwrap()
}

hermes::ktest! {
    fn an_led_starts_off_and_only_its_own_pin_changes() {
        let first = led::get("led0").unwrap();
        // The second's active low, so off is its line high.
        assert_eq!(pins(), 0b10);
        first.on().unwrap();
        assert_eq!(pins(), 0b11);
        assert_eq!(first.is_on(), Ok(true));
        first.off().unwrap();
        assert_eq!(pins(), 0b10);
        assert_eq!(first.is_on(), Ok(false));
    }

    fn one_that_is_active_low_goes_the_other_way() {
        let second = led::get("led1").unwrap();
        second.on().unwrap();
        assert_eq!(pins() & 0b10, 0);
        second.off().unwrap();
        assert_eq!(pins() & 0b10, 0b10);
    }

    fn any_brightness_at_all_is_on_for_a_pin() {
        let first = led::get("led0").unwrap();
        first.set_brightness(1).unwrap();
        assert_eq!(first.is_on(), Ok(true));
        first.set_brightness(0).unwrap();
        assert_eq!(first.is_on(), Ok(false));
        assert_eq!(first.set_brightness(101), Err(LedError::InvalidValue));
    }

    fn a_shared_block_changes_only_the_bits_asked_for() {
        let block = syscon::get("syscon0").unwrap();
        block.write(0, 0b01).unwrap();
        block.update(0, 0b10, 0b10).unwrap();
        assert_eq!(block.read(0), Ok(0b11));
        block.update(0, 0b01, 0).unwrap();
        assert_eq!(block.read(0), Ok(0b10));
        assert_eq!(block.read(0x20), Err(SysconError::OutOfRange));
        assert_eq!(block.read(2), Err(SysconError::NotAligned));
    }
}

hermes::ktest_main!("classes_mps2");
