//! What's above a PWM controller, on every board, with one that only remembers. It says nothing about hardware.
#![no_std]
#![no_main]

use hermes::pwm::{self, Polarity, PwmError};
use hermes_drivers::pwm::emul::EmulChannel;
use hermes_drivers::pwm::emul::pwm_emul0::PWM;

hermes::ktest! {
    fn it_is_found_and_says_its_rate() {
        assert_eq!(pwm::get("pwm_emul0").unwrap().cycles_per_second(0), Ok(1_000_000));
        assert_eq!(pwm::get("pwm_emul0").unwrap().cycles_per_second(9), Err(PwmError::InvalidChannel));
    }

    fn cycles_go_through_and_nanoseconds_come_to_cycles() {
        let device = pwm::get("pwm_emul0").unwrap();
        device.set_cycles(1, 100, 25, Polarity::Inverted).unwrap();
        assert_eq!(PWM.channel(1), Some(EmulChannel { period: 100, pulse: 25, polarity: Polarity::Inverted }));
        assert_eq!(PWM.level_at(1, 24), Some(false));
        assert_eq!(PWM.level_at(1, 25), Some(true));
        device.set_nanoseconds(0, 1_000_000, 250_000, Polarity::Normal).unwrap();
        assert_eq!(PWM.channel(0), Some(EmulChannel { period: 1000, pulse: 250, polarity: Polarity::Normal }));
        assert_eq!(device.set_cycles(0, 10, 11, Polarity::Normal), Err(PwmError::InvalidCycles));
    }
}

hermes::ktest_main!("pwm_emul");
