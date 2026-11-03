//! Bosch's BME280, of temperature, pressure and humidity, and Zephyr's `bme280`, with the compensation
//! its datasheet gives. **This has only ever run against `Emul`**, with one fixed set of the datasheet's
//! example numbers, so it's *model*: nothing here has seen a real part. It's the same on I2C and SPI.

use super::emul::RegisterModel;
use super::transport::{RegisterPart, Style, Transport};
use super::{Channel, SensorError, SensorValue};

const CALIBRATION_TP: u8 = 0x88;
const CALIBRATION_H1: u8 = 0xa1;
const CALIBRATION_H2: u8 = 0xe1;
const ID: u8 = 0xd0;
const RESET: u8 = 0xe0;
const CTRL_HUM: u8 = 0xf2;
const STATUS: u8 = 0xf3;
const CTRL_MEAS: u8 = 0xf4;
const DATA: u8 = 0xf7;

const CHIP_ID: u8 = 0x60;
const RESET_WORD: u8 = 0xb6;
const STATUS_MEASURING: u8 = 1 << 3;
const STATUS_COPYING: u8 = 1 << 0;
const OVERSAMPLE_1: u8 = 1;
const MODE_FORCED: u8 = 1;
/// What a data register holds when that measurement hasn't been made.
const SKIPPED_20: i32 = 0x80000;
const SKIPPED_16: i32 = 0x8000;
/// As many looks at it as a conversion could take, and more.
const POLLS: u32 = 1000;

#[derive(Clone, Copy, Default)]
struct Calibration {
    t1: i32,
    t2: i32,
    t3: i32,
    p1: i64,
    p2: i64,
    p3: i64,
    p4: i64,
    p5: i64,
    p6: i64,
    p7: i64,
    p8: i64,
    p9: i64,
    h1: i32,
    h2: i32,
    h3: i32,
    h4: i32,
    h5: i32,
    h6: i32,
}

impl Calibration {
    fn parse(tp: &[u8; 24], h1: u8, h: &[u8; 7]) -> Self {
        let unsigned = |at: usize| i32::from(u16::from_le_bytes([tp[at], tp[at + 1]]));
        let signed = |at: usize| i32::from(i16::from_le_bytes([tp[at], tp[at + 1]]));
        let p = |at: usize| i64::from(signed(at));
        Self {
            t1: unsigned(0),
            t2: signed(2),
            t3: signed(4),
            p1: i64::from(unsigned(6)),
            p2: p(8),
            p3: p(10),
            p4: p(12),
            p5: p(14),
            p6: p(16),
            p7: p(18),
            p8: p(20),
            p9: p(22),
            h1: i32::from(h1),
            h2: i32::from(i16::from_le_bytes([h[0], h[1]])),
            h3: i32::from(h[2]),
            // Two 12-bit numbers in three bytes, with the middle one shared, each signed.
            h4: i32::from(h[3] as i8) << 4 | i32::from(h[4] & 0xf),
            h5: i32::from(h[5] as i8) << 4 | i32::from(h[4] >> 4),
            h6: i32::from(h[6] as i8),
        }
    }

    /// Hundredths of a degree, and the "fine" temperature the others are corrected by.
    fn temperature(&self, raw: i32) -> (i32, i32) {
        let var1 = (((raw >> 3) - (self.t1 << 1)) * self.t2) >> 11;
        let delta = (raw >> 4) - self.t1;
        let var2 = (((delta * delta) >> 12) * self.t3) >> 14;
        let fine = var1 + var2;
        ((fine * 5 + 128) >> 8, fine)
    }

    /// Pascals in 24.8 fixed point. Zero if what's calibrated would be a division by zero.
    fn pressure(&self, raw: i32, fine: i32) -> u32 {
        let mut var1 = i64::from(fine) - 128_000;
        let mut var2 = var1 * var1 * self.p6;
        var2 += (var1 * self.p5) << 17;
        var2 += self.p4 << 35;
        var1 = ((var1 * var1 * self.p3) >> 8) + ((var1 * self.p2) << 12);
        var1 = (((1i64 << 47) + var1) * self.p1) >> 33;
        if var1 == 0 {
            return 0;
        }
        let mut p = 1_048_576 - i64::from(raw);
        p = (((p << 31) - var2) * 3125) / var1;
        var1 = (self.p9 * (p >> 13) * (p >> 13)) >> 25;
        var2 = (self.p8 * p) >> 19;
        (((p + var1 + var2) >> 8) + (self.p7 << 4)) as u32
    }

    /// Percent, in 22.10 fixed point.
    fn humidity(&self, raw: i32, fine: i32) -> u32 {
        let mut v = fine - 76_800;
        v = (((raw << 14) - (self.h4 << 20) - (self.h5 * v) + 16_384) >> 15)
            * (((((((v * self.h6) >> 10) * (((v * self.h3) >> 11) + 32_768)) >> 10) + 2_097_152) * self.h2 + 8192)
                >> 14);
        v -= ((((v >> 15) * (v >> 15)) >> 7) * self.h1) >> 4;
        (v.clamp(0, 419_430_400) >> 12) as u32
    }
}

pub struct Bme280 {
    calibration: Calibration,
    /// Hundredths of a degree, pascals in 24.8, percent in 22.10.
    sample: Option<(i32, u32, u32)>,
}

impl Default for Bme280 {
    fn default() -> Self {
        Self::new()
    }
}

impl Bme280 {
    pub const fn new() -> Self {
        Self {
            calibration: Calibration {
                t1: 0,
                t2: 0,
                t3: 0,
                p1: 0,
                p2: 0,
                p3: 0,
                p4: 0,
                p5: 0,
                p6: 0,
                p7: 0,
                p8: 0,
                p9: 0,
                h1: 0,
                h2: 0,
                h3: 0,
                h4: 0,
                h5: 0,
                h6: 0,
            },
            sample: None,
        }
    }

    fn wait_until_free(&self, regs: &dyn Transport, bits: u8) -> Result<(), SensorError> {
        for _ in 0..POLLS {
            if regs.read_u8(STATUS)? & bits == 0 {
                return Ok(());
            }
        }
        Err(SensorError::Device)
    }
}

impl RegisterPart for Bme280 {
    fn style(&self) -> Style {
        Style::Plain
    }

    fn init(&mut self, regs: &dyn Transport) -> Result<(), SensorError> {
        if regs.read_u8(ID)? != CHIP_ID {
            return Err(SensorError::WrongPart);
        }
        regs.write(RESET, RESET_WORD)?;
        // It copies its calibration out of its own memory after a reset, and can't be read till then.
        self.wait_until_free(regs, STATUS_COPYING)?;
        let mut tp = [0; 24];
        regs.read(CALIBRATION_TP, &mut tp)?;
        let h1 = regs.read_u8(CALIBRATION_H1)?;
        let mut h = [0; 7];
        regs.read(CALIBRATION_H2, &mut h)?;
        self.calibration = Calibration::parse(&tp, h1, &h);
        // Goes in only when `CTRL_MEAS` is next written.
        regs.write(CTRL_HUM, OVERSAMPLE_1)
    }

    fn fetch(&mut self, regs: &dyn Transport) -> Result<(), SensorError> {
        // One measurement per fetch, and asleep the rest of the time.
        let measure = OVERSAMPLE_1 << 5 | OVERSAMPLE_1 << 2 | MODE_FORCED;
        regs.write(CTRL_MEAS, measure)?;
        self.wait_until_free(regs, STATUS_MEASURING)?;
        let mut data = [0; 8];
        regs.read(DATA, &mut data)?;
        let raw_20 =
            |at: usize| i32::from(data[at]) << 12 | i32::from(data[at + 1]) << 4 | i32::from(data[at + 2]) >> 4;
        let (pressure, temperature) = (raw_20(0), raw_20(3));
        let humidity = i32::from(data[6]) << 8 | i32::from(data[7]);
        if pressure == SKIPPED_20 || temperature == SKIPPED_20 || humidity == SKIPPED_16 {
            return Err(SensorError::Device);
        }
        let (hundredths, fine) = self.calibration.temperature(temperature);
        self.sample = Some((
            hundredths,
            self.calibration.pressure(pressure, fine),
            self.calibration.humidity(humidity, fine),
        ));
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        let (temperature, pressure, humidity) = self.sample.ok_or(SensorError::NoData)?;
        match channel {
            Channel::AmbientTemp => Ok(SensorValue::ratio(i64::from(temperature), 100)),
            // Pascals to kilopascals, on the way from 24.8.
            Channel::Pressure => Ok(SensorValue::ratio(i64::from(pressure), 256 * 1000)),
            Channel::Humidity => Ok(SensorValue::ratio(i64::from(humidity), 1024)),
            _ => Err(SensorError::NotSupported),
        }
    }
}

/// A BME280 from its datasheet, with its example of calibration: only what's asked for gets measured, and
/// it says it's busy for a while. Reading calibration too soon after a reset gets nothing useful.
pub struct Emul {
    raw: (i32, i32, i32),
    data: [u8; 8],
    calibration_tp: [u8; 24],
    calibration_h: [u8; 7],
    h1: u8,
    ctrl_hum: u8,
    ctrl_hum_latched: u8,
    ctrl_meas: u8,
    copying_polls: u32,
    measuring_polls: u32,
    pub measurements: u32,
}

/// The datasheet's example for temperature and pressure, and made-up but typical for humidity.
const fn example_tp() -> [u8; 24] {
    const VALUES: [i32; 12] = [
        27504, 26435, -1000, 36477, -10685, 3024, 2855, 140, -7, 15500, -14600, 6000,
    ];
    let mut out = [0; 24];
    let mut index = 0;
    while index < 12 {
        let value = VALUES[index] as u16;
        out[index * 2] = value as u8;
        out[index * 2 + 1] = (value >> 8) as u8;
        index += 1;
    }
    out
}

impl Emul {
    pub const fn new() -> Self {
        Self {
            // The example's numbers.
            raw: (415_148, 519_888, 30_000),
            data: [0x80, 0, 0, 0x80, 0, 0, 0x80, 0],
            calibration_tp: example_tp(),
            // H2 = 362, H3 = 0, H4 = 313, H5 = 50, H6 = 30
            calibration_h: [0x6a, 0x01, 0x00, 0x13, 0x29, 0x03, 0x1e],
            h1: 75,
            ctrl_hum: 0,
            ctrl_hum_latched: 0,
            ctrl_meas: 0,
            copying_polls: 0,
            measuring_polls: 0,
            measurements: 0,
        }
    }

    /// Pressure, temperature and humidity as it reads them, in its own numbers.
    pub fn set_raw(&mut self, pressure: i32, temperature: i32, humidity: i32) {
        self.raw = (pressure, temperature, humidity);
    }

    fn measure(&mut self) {
        let put = |data: &mut [u8], raw: i32, on: bool| {
            let value = if on { raw } else { SKIPPED_20 };
            data[0] = (value >> 12) as u8;
            data[1] = (value >> 4) as u8;
            data[2] = (value << 4) as u8;
        };
        let temperature_on = (self.ctrl_meas >> 5) & 7 != 0;
        let pressure_on = (self.ctrl_meas >> 2) & 7 != 0;
        put(&mut self.data[0..3], self.raw.0, pressure_on);
        put(&mut self.data[3..6], self.raw.1, temperature_on);
        let humidity = if self.ctrl_hum_latched & 7 != 0 {
            self.raw.2
        } else {
            SKIPPED_16
        };
        self.data[6] = (humidity >> 8) as u8;
        self.data[7] = humidity as u8;
        self.measurements += 1;
    }
}

impl Default for Emul {
    fn default() -> Self {
        Self::new()
    }
}

impl RegisterModel for Emul {
    fn read_register(&mut self, register: u8) -> u8 {
        match register {
            ID => CHIP_ID,
            0x88..=0x9f if self.copying_polls == 0 => self.calibration_tp[usize::from(register - CALIBRATION_TP)],
            CALIBRATION_H1 if self.copying_polls == 0 => self.h1,
            0xe1..=0xe7 if self.copying_polls == 0 => self.calibration_h[usize::from(register - CALIBRATION_H2)],
            CTRL_HUM => self.ctrl_hum,
            STATUS => {
                let mut status = 0;
                if self.copying_polls > 0 {
                    self.copying_polls -= 1;
                    status |= STATUS_COPYING;
                }
                if self.measuring_polls > 0 {
                    self.measuring_polls -= 1;
                    status |= STATUS_MEASURING;
                    if self.measuring_polls == 0 {
                        self.measure();
                        // Back to sleep by itself, which is forced mode.
                        self.ctrl_meas &= !3;
                    }
                }
                status
            }
            CTRL_MEAS => self.ctrl_meas,
            0xf7..=0xfe => self.data[usize::from(register - DATA)],
            _ => 0,
        }
    }

    fn write_register(&mut self, register: u8, value: u8) {
        match register {
            RESET if value == RESET_WORD => {
                *self = Self {
                    raw: self.raw,
                    measurements: self.measurements,
                    copying_polls: 3,
                    ..Self::new()
                }
            }
            CTRL_HUM => self.ctrl_hum = value,
            CTRL_MEAS => {
                self.ctrl_meas = value;
                self.ctrl_hum_latched = self.ctrl_hum;
                if value & 3 == MODE_FORCED {
                    self.measuring_polls = 2;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::SensorPart;
    use super::super::emul::{HostBus, RegisterTarget};
    use super::super::transport::OnI2c;
    use super::*;
    use crate::i2c::I2cBus;

    fn bus() -> HostBus<RegisterTarget<Emul>> {
        HostBus::new(RegisterTarget::new(Emul::new(), 0x76))
    }

    #[test]
    fn the_datasheets_example_comes_to_the_datasheets_answers() {
        let bus = bus();
        let mut part = OnI2c::new(Bme280::new(), 0x76);
        SensorPart::init(&mut part, &bus).unwrap();
        SensorPart::fetch(&mut part, &bus).unwrap();
        // 25.08 degrees, and 100653 pascals, which is what the integer form of it comes to.
        assert_eq!(
            SensorPart::get(&part, Channel::AmbientTemp),
            Ok(SensorValue::micro(25_080_000))
        );
        assert_eq!(
            SensorPart::get(&part, Channel::Pressure).unwrap().as_micro() / 1000,
            100_653
        );
    }

    #[test]
    fn humidity_is_what_the_formula_makes_it() {
        let bus = bus();
        let mut part = OnI2c::new(Bme280::new(), 0x76);
        SensorPart::init(&mut part, &bus).unwrap();
        SensorPart::fetch(&mut part, &bus).unwrap();
        // Worked out from the same formula, in Python, away from this: the raw value is 56316/1024.
        assert_eq!(
            SensorPart::get(&part, Channel::Humidity),
            Ok(SensorValue::micro(54_997_070))
        );
    }

    #[test]
    fn nothing_comes_before_fetching_and_there_are_only_three_channels() {
        let mut part = OnI2c::new(Bme280::new(), 0x76);
        assert_eq!(SensorPart::get(&part, Channel::Pressure), Err(SensorError::NoData));
        let bus = bus();
        SensorPart::init(&mut part, &bus).unwrap();
        SensorPart::fetch(&mut part, &bus).unwrap();
        assert_eq!(SensorPart::get(&part, Channel::AccelX), Err(SensorError::NotSupported));
    }

    #[test]
    fn each_fetch_is_one_new_measurement() {
        let bus = bus();
        let mut part = OnI2c::new(Bme280::new(), 0x76);
        SensorPart::init(&mut part, &bus).unwrap();
        SensorPart::fetch(&mut part, &bus).unwrap();
        let first = SensorPart::get(&part, Channel::AmbientTemp).unwrap();
        bus.target(|target| target.model.set_raw(415_148, 530_000, 30_000));
        SensorPart::fetch(&mut part, &bus).unwrap();
        assert_ne!(SensorPart::get(&part, Channel::AmbientTemp).unwrap(), first);
        assert_eq!(bus.target(|target| target.model.measurements), 2);
    }

    #[test]
    fn a_part_that_has_not_finished_copying_calibration_is_waited_for() {
        // Reset leaves it copying for three looks, so `init` has to have looked.
        let bus = bus();
        let mut part = OnI2c::new(Bme280::new(), 0x76);
        SensorPart::init(&mut part, &bus).unwrap();
        assert_eq!(part.part.calibration.t1, 27504);
        assert_eq!(part.part.calibration.h2, 362);
        assert_eq!(part.part.calibration.h4, 313);
        assert_eq!(part.part.calibration.h5, 50);
    }

    #[test]
    fn the_shared_byte_of_calibration_splits_with_each_half_signed() {
        let calibration = Calibration::parse(&[0; 24], 0, &[0, 0, 0, 0xff, 0x5a, 0xff, 0]);
        assert_eq!(calibration.h4, -16 | 0xa);
        assert_eq!(calibration.h5, -16 | 0x5);
    }

    #[test]
    fn a_different_part_on_the_address_is_refused() {
        struct Other;
        impl RegisterModel for Other {
            fn read_register(&mut self, _: u8) -> u8 {
                0x58
            }
            fn write_register(&mut self, _: u8, _: u8) {}
        }
        let bus = HostBus::new(RegisterTarget::new(Other, 0x76));
        assert_eq!(
            SensorPart::init(&mut OnI2c::new(Bme280::new(), 0x76), &bus),
            Err(SensorError::WrongPart)
        );
    }

    #[test]
    fn humidity_not_latched_comes_back_as_skipped_and_is_an_error() {
        let bus = bus();
        let mut part = OnI2c::new(Bme280::new(), 0x76);
        SensorPart::init(&mut part, &bus).unwrap();
        bus.write(0x76, &[CTRL_HUM, 0]).unwrap();
        assert_eq!(SensorPart::fetch(&mut part, &bus), Err(SensorError::Device));
    }

    #[test]
    fn on_spi_it_gives_the_same_answers() {
        use super::super::emul_spi::{SpiHost, SpiRegisterTarget};
        let bus = SpiHost::new(SpiRegisterTarget::bosch(Emul::new()));
        let regs = bus.registers(Style::Plain);
        let mut part = Bme280::new();
        RegisterPart::init(&mut part, &regs).unwrap();
        RegisterPart::fetch(&mut part, &regs).unwrap();
        assert_eq!(
            RegisterPart::get(&part, Channel::AmbientTemp),
            Ok(SensorValue::micro(25_080_000))
        );
        assert_eq!(
            RegisterPart::get(&part, Channel::Humidity),
            Ok(SensorValue::micro(54_997_070))
        );
        assert_eq!(bus.target(|target| target.model.measurements), 1);
        assert_eq!(bus.violations(), 0);
    }
}
