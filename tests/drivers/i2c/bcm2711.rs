//! The BCM2711's BSC1 under QEMU's model of it, `bcm2835-i2c`, on `rpi_4b`, with QEMU's models of real parts on
//! its bus: a DS1338 as the DS1307, whose calendar is QEMU's from `-rtc base=`; a PCA9548 as the TCA9548A, with
//! a DPS310 behind channel 3, whose fixed sample QEMU took from a real part, and a PCA9554 behind channel 5, whose
//! pins the test bench watches and drives from outside the machine.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use hermes::gpio::{self, GpioError, GpioPort, PinConfig, PinInterrupt, Pull};
use hermes::i2c::{self, I2cBus, I2cError};
use hermes::rtc::{self, DateTime, RtcError};
use hermes::sensor::{self, Channel};
use hermes::test::bench;

const DS1307: u8 = 0x68;
const SWITCH: u8 = 0x70;
const DPS310: u8 = 0x77;
const PCA9554: u8 = 0x20;

fn root() -> &'static (dyn I2cBus + Sync) {
    i2c::get("i2c1").expect("it should have started")
}

/// What the switch has joined, by asking it on the root bus.
fn switched() -> u8 {
    let mut control = [0];
    root().read(SWITCH, &mut control).unwrap();
    control[0]
}

/// The expander's pins as QEMU drives them, pin 0 as bit 0, which the bench sees from the first time it's asked.
fn outside() -> u8 {
    static LINES: AtomicU64 = AtomicU64::new(0);
    bench(
        "outputs",
        format_args!("{:#x} /machine/peripheral/expander", (&raw const LINES) as usize),
    );
    LINES.load(SeqCst) as u8
}

fn expander() -> &'static (dyn GpioPort + Sync) {
    static WATCHING: AtomicBool = AtomicBool::new(false);
    if !WATCHING.swap(true, SeqCst) {
        // From reset every pin's an input, high, and only changes are told.
        outside();
    }
    gpio::get("expander").expect("it should have started")
}

/// The clock's time once its second has just changed, within ten seconds of the kernel's clock.
fn next_second() -> DateTime {
    let rtc = rtc::get("rtc0").unwrap();
    let first = rtc.get_time().unwrap();
    let deadline = hermes::time::uptime_millis() + 10_000;
    loop {
        let now = rtc.get_time().unwrap();
        if now != first {
            return now;
        }
        assert!(
            hermes::time::uptime_millis() < deadline,
            "the clock stopped at {first:?}"
        );
    }
}

hermes::ktest! {
    fn whats_on_the_bus_answers_and_nothing_else_does() {
        assert_eq!(root().probe(DS1307), Ok(true));
        assert_eq!(root().probe(SWITCH), Ok(true));
        assert_eq!(root().probe(0x69), Ok(false));
        assert_eq!(root().write(0x69, &[1, 2]), Err(I2cError::AddressNack));
        let mut buffer = [0; 2];
        assert_eq!(root().read(0x69, &mut buffer), Err(I2cError::AddressNack));
        assert_eq!(root().probe(DS1307), Ok(true), "and the bus is none the worse for it");
    }

    fn a_write_then_a_read_and_a_long_read() {
        // The DS1338's RAM, from 8, through its register pointer: a stream of 56 bytes written and read back.
        let mut data = [0; 57];
        data[0] = 8;
        for (index, byte) in data[1..].iter_mut().enumerate() {
            *byte = index as u8 ^ 0x5a;
        }
        root().write(DS1307, &data).unwrap();
        let mut back = [0; 56];
        root().write_read(DS1307, &[8], &mut back).unwrap();
        assert_eq!(back[..], data[1..]);
    }

    // QEMU's -rtc base is 2024-02-29 23:59:50; its calendar, not this one, says what comes after.
    fn the_clock_runs_on_qemus_calendar() {
        let rtc = rtc::get("rtc0").unwrap();
        let start = rtc.get_time().unwrap();
        assert_eq!((start.year, start.month, start.day, start.hour, start.minute), (2024, 2, 29, 23, 59), "{start:?}");
        rtc.set_time(&DateTime::new(2023, 12, 31, 23, 59, 59)).unwrap();
        let then = next_second();
        assert_eq!(then, DateTime::new(2024, 1, 1, 0, 0, 0));
        rtc.set_time(&DateTime::new(2028, 2, 28, 23, 59, 59)).unwrap();
        assert_eq!(next_second(), DateTime::new(2028, 2, 29, 0, 0, 0), "2028 is a leap year");
        rtc.set_time(&DateTime::new(2099, 12, 31, 23, 59, 58)).unwrap();
        assert_eq!(rtc.set_time(&DateTime::new(2100, 1, 1, 0, 0, 0)), Err(RtcError::OutOfRange));
    }

    // QEMU's fixed sample, taken at one sample a measurement: 24.738430 °C and 92.946311 kPa, as Python's
    // fractions work them out from its registers with the datasheet's formulas.
    fn the_pressure_sensor_behind_channel_3() {
        let dps310 = sensor::get("pressure").expect("it should have started");
        dps310.fetch().unwrap();
        assert_eq!(dps310.get(Channel::AmbientTemp).unwrap().as_micro(), 24_738_430);
        assert_eq!(dps310.get(Channel::Pressure).unwrap().as_micro(), 92_946_311);
        assert_eq!(switched(), 1 << 3);
        assert_eq!(root().probe(DPS310), Ok(true), "channel 3 is still joined");
        assert_eq!(root().probe(PCA9554), Ok(false), "channel 5 isn't");
    }

    fn the_expanders_outputs_seen_outside_and_inputs_driven_from_there() {
        let port = expander();
        // Each pin's taken low before it's high, as the bench only sees changes, and they start high.
        port.configure(0, PinConfig::output(false)).unwrap();
        assert_eq!(switched(), 1 << 5);
        assert_eq!(root().probe(DPS310), Ok(false), "channel 3 isn't joined");
        port.configure(1, PinConfig::output(false)).unwrap();
        port.set(1, true).unwrap();
        port.configure(2, PinConfig::output(true).active_low()).unwrap();
        assert_eq!(outside() & 0b111, 0b010);
        port.set(0, true).unwrap();
        port.toggle(1).unwrap();
        port.set(2, false).unwrap();
        assert_eq!(outside() & 0b111, 0b101);
        assert!(port.get(0).unwrap());
        port.configure(6, PinConfig::input()).unwrap();
        port.configure(7, PinConfig::input().active_low()).unwrap();
        bench("qtest", format_args!("set_irq_in /machine/peripheral/expander unnamed-gpio-in 6 0"));
        bench("qtest", format_args!("set_irq_in /machine/peripheral/expander unnamed-gpio-in 7 0"));
        assert!(!port.get(6).unwrap());
        assert!(port.get(7).unwrap());
        bench("qtest", format_args!("set_irq_in /machine/peripheral/expander unnamed-gpio-in 6 1"));
        assert!(port.get(6).unwrap());
        assert_eq!(port.set(6, true), Err(GpioError::NotOutput));
        assert_eq!(port.configure(5, PinConfig::input().pull(Pull::Up)), Err(GpioError::Unsupported));
        assert_eq!(port.interrupt_configure(6, PinInterrupt::EdgeBoth), Err(GpioError::Unsupported));
    }
}

hermes::ktest_main!("bcm2711_i2c");
