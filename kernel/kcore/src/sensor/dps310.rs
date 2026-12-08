//! Infineon's DPS310 barometric pressure and temperature sensor on I2C, `infineon,dps310`, as Zephyr's `dps310`:
//! eighteen bytes of calibration coefficients read once, and a temperature then a pressure measured on command,
//! each compensated as the datasheet has it, at one sample a measurement, whose scale factor is 524288.
//!
//! MEAS_CFG is read and only its three control bits changed, as Linux's driver does, where Zephyr's writes the
//! whole register: its top bits are the part's own, read only, and QEMU's model, which has a fixed sample and
//! nothing else, keeps whatever's written there, ready bits included. And the product ID is held to 0x10, as
//! Zephyr's, unless the node says `hermes,unanswered-product-id`, for QEMU's model, which doesn't answer for that
//! register and reads it as 0xff: then 0xff is let pass, and only that.
//!
//! The arithmetic is the datasheet's, in integers: the temperature in millionths of a degree, and the pressure's
//! polynomial over one common denominator, which fits in 128 bits, each rounded down.

use super::{Channel, SensorError, SensorPart, SensorValue, read_u8};
use crate::i2c::I2cBus;

pub const PRS_B2: u8 = 0x00;
pub const TMP_B2: u8 = 0x03;
pub const PRS_CFG: u8 = 0x06;
pub const TMP_CFG: u8 = 0x07;
pub const MEAS_CFG: u8 = 0x08;
pub const CFG_REG: u8 = 0x09;
pub const PRODUCT_ID: u8 = 0x0d;
pub const COEF: u8 = 0x10;
pub const COEF_SRCE: u8 = 0x28;

pub const PRODUCT: u8 = 0x10;
const MEAS_CTRL: u8 = 0x07;
const MEAS_TEMPERATURE: u8 = 0x02;
const MEAS_PRESSURE: u8 = 0x01;
pub const PRS_RDY: u8 = 1 << 4;
pub const TMP_RDY: u8 = 1 << 5;
/// COEF_RDY and SENSOR_RDY: the coefficients are loaded, and the part is ready.
pub const SELF_INIT_OK: u8 = 0xc0;
/// Which temperature sensor the coefficients are for, the ASIC's or the MEMS element's, as TMP_CFG wants it.
const COEF_SRCE_MASK: u8 = 0x80;
/// One sample a measurement, one a second: the scale factor's 524288.
const OSR_1: u8 = 0x00;
pub const SCALE: i128 = 524_288;
/// The temperature fix Zephyr writes, for parts that read too hot after a reset.
const BUG_FIX: [[u8; 2]; 5] = [[0x0e, 0xa5], [0x0f, 0x96], [0x62, 0x02], [0x0e, 0x00], [0x0f, 0x00]];

/// The compensation coefficients, from the eighteen bytes at COEF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Coefficients {
    pub c0: i32,
    pub c1: i32,
    pub c00: i32,
    pub c10: i32,
    pub c01: i32,
    pub c11: i32,
    pub c20: i32,
    pub c21: i32,
    pub c30: i32,
}

/// `value`'s low `bits` as a two's complement number.
const fn signed(value: u32, bits: u32) -> i32 {
    ((value << (32 - bits)) as i32) >> (32 - bits)
}

impl Coefficients {
    pub fn from_raw(raw: &[u8; 18]) -> Self {
        let r = |i: usize| u32::from(raw[i]);
        let be16 = |i: usize| i32::from(i16::from_be_bytes([raw[i], raw[i + 1]]));
        Self {
            c0: signed(r(0) << 4 | r(1) >> 4, 12),
            c1: signed((r(1) & 0xf) << 8 | r(2), 12),
            c00: signed(r(3) << 12 | r(4) << 4 | r(5) >> 4, 20),
            c10: signed((r(5) & 0xf) << 16 | r(6) << 8 | r(7), 20),
            c01: be16(8),
            c11: be16(10),
            c20: be16(12),
            c21: be16(14),
            c30: be16(16),
        }
    }

    /// Millionths of a degree Celsius, from a raw temperature.
    pub fn temperature(&self, raw: i32) -> i64 {
        i64::from(self.c0) * 500_000 + (i128::from(self.c1) * i128::from(raw) * 1_000_000).div_euclid(SCALE) as i64
    }

    /// Millipascals, which are millionths of a kilopascal, from a raw pressure and the raw temperature with it.
    pub fn pressure(&self, raw: i32, raw_temperature: i32) -> i64 {
        let (p, t, k) = (i128::from(raw), i128::from(raw_temperature), SCALE);
        let c = |value: i32| i128::from(value);
        // Every term over k⁴, which is the temperature's k and the pressure's k³.
        let numerator = c(self.c00) * k * k * k * k
            + p * c(self.c10) * k * k * k
            + p * p * c(self.c20) * k * k
            + p * p * p * c(self.c30) * k
            + t * c(self.c01) * k * k * k
            + t * p * c(self.c11) * k * k
            + t * p * p * c(self.c21) * k;
        (numerator * 1000).div_euclid(k * k * k * k) as i64
    }
}

fn read_24(bus: &dyn I2cBus, address: u8, register: u8) -> Result<i32, SensorError> {
    let mut raw = [0; 3];
    bus.write_read(address, &[register], &mut raw)?;
    Ok(signed(
        u32::from(raw[0]) << 16 | u32::from(raw[1]) << 8 | u32::from(raw[2]),
        24,
    ))
}

pub struct Dps310 {
    address: u8,
    coefficients: Coefficients,
    /// How many times to look for a measurement, or for the part to be ready.
    polls: u32,
    /// 0xff is taken as the product ID not being answered for, as by QEMU's model.
    unanswered_id: bool,
    raw_temperature: Option<i32>,
    raw_pressure: Option<i32>,
}

impl Dps310 {
    pub const fn new(address: u8, polls: u32, unanswered_id: bool) -> Self {
        Self {
            address,
            coefficients: Coefficients {
                c0: 0,
                c1: 0,
                c00: 0,
                c10: 0,
                c01: 0,
                c11: 0,
                c20: 0,
                c21: 0,
                c30: 0,
            },
            polls,
            unanswered_id,
            raw_temperature: None,
            raw_pressure: None,
        }
    }

    fn write(&self, bus: &dyn I2cBus, register: u8, value: u8) -> Result<(), SensorError> {
        bus.write(self.address, &[register, value])?;
        Ok(())
    }

    fn poll(&self, bus: &dyn I2cBus, wanted: u8) -> Result<(), SensorError> {
        for _ in 0..self.polls {
            if read_u8(bus, self.address, MEAS_CFG)? & wanted == wanted {
                return Ok(());
            }
        }
        Err(SensorError::Device)
    }

    /// A measurement of one kind, on command, and its raw value when it's ready.
    fn measure(&self, bus: &dyn I2cBus, command: u8, ready: u8, register: u8) -> Result<i32, SensorError> {
        let meas = read_u8(bus, self.address, MEAS_CFG)?;
        self.write(bus, MEAS_CFG, meas & !MEAS_CTRL | command)?;
        self.poll(bus, ready)?;
        read_24(bus, self.address, register)
    }
}

impl SensorPart for Dps310 {
    fn init(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        let product = read_u8(bus, self.address, PRODUCT_ID)?;
        if product != PRODUCT && !(self.unanswered_id && product == 0xff) {
            return Err(SensorError::WrongPart);
        }
        self.poll(bus, SELF_INIT_OK)?;
        let mut raw = [0; 18];
        bus.write_read(self.address, &[COEF], &mut raw)?;
        self.coefficients = Coefficients::from_raw(&raw);
        let source = read_u8(bus, self.address, COEF_SRCE)? & COEF_SRCE_MASK;
        self.write(bus, PRS_CFG, OSR_1)?;
        self.write(bus, TMP_CFG, source | OSR_1)?;
        let meas = read_u8(bus, self.address, MEAS_CFG)?;
        self.write(bus, MEAS_CFG, meas & !MEAS_CTRL)?;
        // No shift of the results, which only more than eight samples a measurement need.
        self.write(bus, CFG_REG, 0)?;
        for [register, value] in BUG_FIX {
            self.write(bus, register, value)?;
        }
        Ok(())
    }

    /// A temperature, then a pressure compensated by it.
    fn fetch(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        let temperature = self.measure(bus, MEAS_TEMPERATURE, TMP_RDY, TMP_B2)?;
        let pressure = self.measure(bus, MEAS_PRESSURE, PRS_RDY, PRS_B2)?;
        self.raw_temperature = Some(temperature);
        self.raw_pressure = Some(pressure);
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        let temperature = self.raw_temperature.ok_or(SensorError::NoData)?;
        match channel {
            Channel::AmbientTemp => Ok(SensorValue::micro(self.coefficients.temperature(temperature))),
            Channel::Pressure => {
                let pressure = self.raw_pressure.ok_or(SensorError::NoData)?;
                Ok(SensorValue::micro(self.coefficients.pressure(pressure, temperature)))
            }
            _ => Err(SensorError::NotSupported),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i2c::{I2cError, I2cMsg};
    use core::cell::RefCell;

    const ADDRESS: u8 = 0x77;

    /// QEMU's `dps310`, from its reset state: a register pointer the first byte sets, fixed samples, and whatever's
    /// written to the configuration registers kept as it is.
    struct Chip {
        regs: RefCell<[u8; 0x33]>,
        product: u8,
    }

    const RESET: [u8; 0x33] = [
        0xfe, 0x2f, 0xee, 0x02, 0x69, 0xa6, 0x00, 0x80, 0xf0, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x0e, 0x1e,
        0xdd, 0x13, 0xca, 0x5f, 0x21, 0x52, 0xf9, 0xc6, 0x04, 0xd1, 0xdb, 0x47, 0x00, 0x5b, 0xfb, 0x3a, 0x00, 0x00,
        0x20, 0x49, 0x4e, 0xa5, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x60, 0x15, 0x02,
    ];

    impl Chip {
        fn new() -> Self {
            Self {
                regs: RefCell::new(RESET),
                product: 0xff,
            }
        }
    }

    impl I2cBus for Chip {
        fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
            if address != ADDRESS {
                return Err(I2cError::AddressNack);
            }
            let mut pointer = 0;
            let mut regs = self.regs.borrow_mut();
            for message in messages {
                match message {
                    I2cMsg::Write(data) => {
                        pointer = usize::from(data[0]);
                        for byte in &data[1..] {
                            if [PRS_CFG, TMP_CFG, MEAS_CFG, CFG_REG].contains(&(pointer as u8)) {
                                regs[pointer] = *byte;
                            }
                            pointer += 1;
                        }
                    }
                    I2cMsg::Read(buffer) => {
                        for byte in buffer.iter_mut() {
                            *byte = if pointer == usize::from(PRODUCT_ID) {
                                self.product
                            } else {
                                regs[pointer]
                            };
                            pointer += 1;
                        }
                    }
                }
            }
            Ok(())
        }
    }

    #[test]
    fn negative_coefficients_of_twelve_and_twenty_bits_are_sign_extended() {
        let mut raw = [0; 18];
        raw[..8].copy_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        let c = Coefficients::from_raw(&raw);
        assert_eq!((c.c0, c.c1, c.c00, c.c10), (-1, -1, -1, -1));
        raw[..8].copy_from_slice(&[0x80, 0x08, 0x00, 0x80, 0x00, 0x08, 0x00, 0x00]);
        let c = Coefficients::from_raw(&raw);
        assert_eq!((c.c0, c.c1, c.c00, c.c10), (-2048, -2048, -524_288, -524_288));
    }

    #[test]
    fn the_coefficients_are_the_datasheets() {
        let mut raw = [0; 18];
        raw.copy_from_slice(&RESET[0x10..0x22]);
        assert_eq!(
            Coefficients::from_raw(&raw),
            Coefficients {
                c0: 225,
                c1: -291,
                c00: 81061,
                c10: -57006,
                c01: -1594,
                c11: 1233,
                c20: -9401,
                c21: 91,
                c30: -1222,
            }
        );
    }

    // What QEMU's fixed samples come to at one sample a measurement, which its reset PRS_CFG and TMP_CFG say they
    // were taken at: 24.738430 °C and 92.946311 kPa, as Python's fractions work them out.
    #[test]
    fn qemus_samples_are_a_warm_day_at_altitude() {
        let chip = Chip::new();
        let mut part = Dps310::new(ADDRESS, 10, true);
        part.init(&chip).unwrap();
        part.fetch(&chip).unwrap();
        assert_eq!(part.get(Channel::AmbientTemp).unwrap().as_micro(), 24_738_430);
        assert_eq!(part.get(Channel::Pressure).unwrap().as_micro(), 92_946_311);
        assert_eq!(part.get(Channel::Humidity), Err(SensorError::NotSupported));
    }

    #[test]
    fn meas_cfg_keeps_its_own_bits() {
        let chip = Chip::new();
        let mut part = Dps310::new(ADDRESS, 10, true);
        part.init(&chip).unwrap();
        assert_eq!(chip.regs.borrow()[MEAS_CFG as usize], 0xf0, "idle, its ready bits left");
        assert_eq!(
            chip.regs.borrow()[TMP_CFG as usize],
            0x80,
            "the MEMS element's, as COEF_SRCE says"
        );
        part.fetch(&chip).unwrap();
        assert_eq!(chip.regs.borrow()[MEAS_CFG as usize], 0xf0 | MEAS_PRESSURE);
    }

    #[test]
    fn another_part_or_one_not_ready_is_refused() {
        let mut chip = Chip::new();
        assert_eq!(
            Dps310::new(ADDRESS, 10, false).init(&chip),
            Err(SensorError::WrongPart),
            "a real part's 0xff is no DPS310"
        );
        chip.product = 0x11;
        assert_eq!(Dps310::new(ADDRESS, 10, true).init(&chip), Err(SensorError::WrongPart));
        chip.product = PRODUCT;
        chip.regs.borrow_mut()[MEAS_CFG as usize] = 0x40;
        assert_eq!(Dps310::new(ADDRESS, 10, true).init(&chip), Err(SensorError::Device));
        let part = Dps310::new(ADDRESS, 10, true);
        assert_eq!(part.get(Channel::AmbientTemp), Err(SensorError::NoData));
    }

    #[test]
    fn a_measurement_that_never_comes_fails() {
        let chip = Chip::new();
        let mut part = Dps310::new(ADDRESS, 10, true);
        part.init(&chip).unwrap();
        chip.regs.borrow_mut()[MEAS_CFG as usize] = SELF_INIT_OK | TMP_RDY;
        assert_eq!(part.fetch(&chip), Err(SensorError::Device));
        assert_eq!(part.get(Channel::Pressure), Err(SensorError::NoData));
    }

    #[test]
    fn the_extremes_dont_overflow() {
        let c = Coefficients {
            c0: -2048,
            c1: -2048,
            c00: -524_288,
            c10: -524_288,
            c01: -32768,
            c11: -32768,
            c20: -32768,
            c21: -32768,
            c30: -32768,
        };
        for (p, t) in [(-8_388_608, -8_388_608), (8_388_607, 8_388_607)] {
            c.temperature(t);
            c.pressure(p, t);
        }
    }
}
