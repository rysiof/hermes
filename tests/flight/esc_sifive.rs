//! OneShot125 on QEMU's SiFive PWM, by its registers: three motors on its three channels, which share the
//! one period it has. There's no output on QEMU to look at, so what's shown is what it was told.
#![no_std]
#![no_main]

use hermes::esc::{AnalogEsc, FULL, Protocol, Timing};
use hermes::pwm;

const BASE: usize = 0x1002_0000;
const CONFIG: usize = 0x00;
const COMPARE0: usize = 0x20;
const CONFIG_SCALE_MASK: u32 = 0xf;

fn read(offset: usize) -> u32 {
    // SAFETY: registers of a device on this machine, as the devicetree says.
    unsafe { ((BASE + offset) as *const u32).read_volatile() }
}

hermes::ktest! {
    fn three_motors_share_its_period_and_have_a_pulse_each() {
        let device = pwm::get("pwm0").unwrap();
        // 500 MHz, so 2 kHz is a period of 250000 cycles, which takes a scale of 2 to fit in 16 bits.
        assert_eq!(device.cycles_per_second(0), Ok(500_000_000));
        let motors = AnalogEsc::new(device, [0, 1, 2], Timing::new(Protocol::OneShot125, 2000).unwrap());
        motors.set_all(&[0, 500, FULL]).unwrap();
        assert_eq!(read(CONFIG) & CONFIG_SCALE_MASK, 2);
        assert_eq!(read(COMPARE0), (250_000 - 1) >> 2);
        // Each output's high from its compare to the end of the period: from 125, 187.5 and 250 us before it.
        assert_eq!(read(COMPARE0 + 4), (250_000 - 62_500) >> 2);
        assert_eq!(read(COMPARE0 + 8), (250_000 - 93_750) >> 2);
        assert_eq!(read(COMPARE0 + 12), (250_000 - 125_000) >> 2);
        motors.off().unwrap();
        assert_eq!(read(COMPARE0 + 4), 0xffff);
    }
}

hermes::ktest_main!("esc_sifive");
