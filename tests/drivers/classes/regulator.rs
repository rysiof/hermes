//! Regulators on QEMU's `mps2-fpgaio`, whose pins remember. It's what the pin's told that this shows.
#![no_std]
#![no_main]

use hermes::regulator::{self, RegulatorError};

const FPGAIO_LED: usize = 0x4002_8000;

fn pins() -> u32 {
    // SAFETY: a register of a device on this machine.
    unsafe { (FPGAIO_LED as *const u32).read_volatile() }
}

hermes::ktest! {
    fn one_that_is_off_turns_on_for_the_first_and_off_for_the_last() {
        let vdd = regulator::get("vdd").unwrap();
        assert!(!vdd.is_enabled());
        assert_eq!(pins() & 1, 0);
        vdd.enable().unwrap();
        vdd.enable().unwrap();
        assert_eq!(pins() & 1, 1);
        vdd.disable().unwrap();
        assert_eq!(pins() & 1, 1, "someone still wants it");
        assert!(vdd.is_enabled());
        vdd.disable().unwrap();
        assert_eq!(pins() & 1, 0);
        assert_eq!(vdd.disable(), Err(RegulatorError::NotEnabled));
    }

    fn one_that_is_always_on_started_on_and_stays_there() {
        let core = regulator::get("vcore").unwrap();
        assert!(core.is_enabled());
        assert_eq!(pins() & 2, 2);
        assert_eq!(core.disable(), Err(RegulatorError::AlwaysOn));
        assert_eq!(pins() & 2, 2);
    }

    fn it_says_its_voltage() {
        assert_eq!(regulator::get("vdd").unwrap().microvolts(), Ok(3_300_000));
        assert_eq!(regulator::get("vcore").unwrap().microvolts(), Ok(1_200_000));
    }
}

hermes::ktest_main!("classes_regulator");
