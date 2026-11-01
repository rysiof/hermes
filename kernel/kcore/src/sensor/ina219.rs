//! TI's INA219, of current and power through a shunt, and Zephyr's `ina219`, with the calibration its
//! datasheet gives. **This has only ever run against `Emul`**, so it's *model*.

use super::emul::RegisterModel;
use super::{Channel, SensorError, SensorPart, SensorValue, read_be16, write_be16};
use crate::i2c::I2cBus;

const CONFIG: u8 = 0;
const SHUNT: u8 = 1;
const BUS: u8 = 2;
const POWER: u8 = 3;
const CURRENT: u8 = 4;
const CALIBRATION: u8 = 5;

const CONFIG_RESET: u16 = 1 << 15;
/// 32 V, 320 mV, 12 bits for both, continuously.
const CONFIG_DEFAULT: u16 = 0x399f;
const BUS_OVERFLOW: u16 = 1 << 0;
const BUS_CONVERSION_READY: u16 = 1 << 1;
const BUS_SHIFT: u16 = 3;
const BUS_MICROVOLTS_PER_COUNT: i64 = 4000;
const SHUNT_MICROVOLTS_PER_COUNT_TIMES_10: i64 = 100;
/// Power is this many current counts' worth, whatever those are.
const POWER_COUNTS: i64 = 20;
const POLLS: u32 = 1000;

/// As its datasheet has it: 0.04096 / (current LSB * shunt), in amperes and ohms.
pub const fn calibration(current_lsb_microamps: u32, shunt_micro_ohms: u32) -> u64 {
    40_960_000_000u64 / (current_lsb_microamps as u64 * shunt_micro_ohms as u64)
}

pub struct Ina219 {
    address: u8,
    calibration: u16,
    current_lsb_microamps: i64,
    sample: Option<(u16, i16, i16, u16)>,
}

impl Ina219 {
    pub const fn new(address: u8, current_lsb_microamps: u32, shunt_micro_ohms: u32) -> Self {
        Self {
            address,
            calibration: calibration(current_lsb_microamps, shunt_micro_ohms) as u16,
            current_lsb_microamps: current_lsb_microamps as i64,
            sample: None,
        }
    }
}

impl SensorPart for Ina219 {
    fn init(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        write_be16(bus, self.address, CONFIG, CONFIG_RESET)?;
        write_be16(bus, self.address, CONFIG, CONFIG_DEFAULT)?;
        write_be16(bus, self.address, CALIBRATION, self.calibration)?;
        if read_be16(bus, self.address, CALIBRATION)? != self.calibration {
            return Err(SensorError::Device);
        }
        Ok(())
    }

    fn fetch(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        // Waiting for a conversion, which reading the power register then clears.
        let mut voltage = 0;
        if !(0..POLLS).any(|_| {
            voltage = read_be16(bus, self.address, BUS).unwrap_or(0);
            voltage & BUS_CONVERSION_READY != 0
        }) {
            return Err(SensorError::Device);
        }
        if voltage & BUS_OVERFLOW != 0 {
            return Err(SensorError::Overflow);
        }
        let shunt = read_be16(bus, self.address, SHUNT)? as i16;
        let current = read_be16(bus, self.address, CURRENT)? as i16;
        let power = read_be16(bus, self.address, POWER)?;
        self.sample = Some((voltage >> BUS_SHIFT, shunt, current, power));
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        let (voltage, shunt, current, power) = self.sample.ok_or(SensorError::NoData)?;
        match channel {
            Channel::Voltage => Ok(SensorValue::micro(i64::from(voltage) * BUS_MICROVOLTS_PER_COUNT)),
            Channel::ShuntVoltage => Ok(SensorValue::micro(
                i64::from(shunt) * SHUNT_MICROVOLTS_PER_COUNT_TIMES_10 / 10,
            )),
            Channel::Current => Ok(SensorValue::micro(i64::from(current) * self.current_lsb_microamps)),
            Channel::Power => Ok(SensorValue::micro(
                i64::from(power) * POWER_COUNTS * self.current_lsb_microamps,
            )),
            _ => Err(SensorError::NotSupported),
        }
    }
}

/// From the datasheet: with no calibration, current and power read zero, and they're worked out from
/// the shunt and the bus as the part does. Registers are in two bytes, high first.
pub struct Emul {
    config: u16,
    calibration: u16,
    shunt_counts: i16,
    bus_counts: u16,
    overflow: bool,
    ready: bool,
    high: Option<u8>,
    read_low: Option<u8>,
    pub resets: u32,
}

impl Emul {
    pub const fn new() -> Self {
        Self {
            config: CONFIG_DEFAULT,
            calibration: 0,
            shunt_counts: 0,
            bus_counts: 0,
            overflow: false,
            ready: false,
            high: None,
            read_low: None,
            resets: 0,
        }
    }

    pub fn set_counts(&mut self, shunt: i16, bus: u16) {
        self.shunt_counts = shunt;
        self.bus_counts = bus;
        self.ready = true;
    }

    pub fn set_overflow(&mut self, overflow: bool) {
        self.overflow = overflow;
    }

    fn current(&self) -> i16 {
        (i64::from(self.shunt_counts) * i64::from(self.calibration) / 4096) as i16
    }

    fn register(&mut self, register: u8) -> u16 {
        match register {
            CONFIG => self.config,
            SHUNT => self.shunt_counts as u16,
            BUS => {
                self.bus_counts << BUS_SHIFT
                    | (u16::from(self.ready) * BUS_CONVERSION_READY)
                    | (u16::from(self.overflow) * BUS_OVERFLOW)
            }
            POWER => {
                self.ready = false;
                (i64::from(self.current()) * i64::from(self.bus_counts) / 5000) as u16
            }
            CURRENT => self.current() as u16,
            CALIBRATION => self.calibration,
            _ => 0,
        }
    }
}

impl Default for Emul {
    fn default() -> Self {
        Self::new()
    }
}

impl RegisterModel for Emul {
    /// The pointer stays on one register, and bytes go high then low.
    fn advance(&self, _pointer: u8, _first_byte: u8) -> bool {
        false
    }

    fn read_register(&mut self, register: u8) -> u8 {
        if let Some(low) = self.read_low.take() {
            return low;
        }
        let [high, low] = self.register(register).to_be_bytes();
        self.read_low = Some(low);
        high
    }

    fn write_register(&mut self, register: u8, value: u8) {
        let Some(high) = self.high.take() else {
            self.high = Some(value);
            return;
        };
        let word = u16::from_be_bytes([high, value]);
        match register {
            CONFIG if word & CONFIG_RESET != 0 => {
                self.config = CONFIG_DEFAULT;
                self.calibration = 0;
                self.resets += 1;
            }
            CONFIG => self.config = word,
            CALIBRATION => self.calibration = word & !1,
            _ => {}
        }
    }

    fn stopped(&mut self) {
        self.high = None;
        self.read_low = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::emul::{HostBus, RegisterTarget};
    use super::*;

    // The datasheet's example, near enough: a 0.1 ohm shunt, with 100 microamps a count.
    const LSB: u32 = 100;
    const SHUNT_OHMS: u32 = 100_000;

    fn started() -> (HostBus<RegisterTarget<Emul>>, Ina219) {
        let bus = HostBus::new(RegisterTarget::new(Emul::new(), 0x40));
        let mut part = Ina219::new(0x40, LSB, SHUNT_OHMS);
        part.init(&bus).unwrap();
        (bus, part)
    }

    #[test]
    fn calibration_is_the_datasheets() {
        assert_eq!(calibration(LSB, SHUNT_OHMS), 4096);
    }

    #[test]
    fn its_reset_is_used_and_calibration_goes_in_after_it() {
        let (bus, _) = started();
        assert_eq!(bus.target(|target| target.model.resets), 1);
        assert_eq!(bus.target(|target| target.model.calibration), 4096);
    }

    #[test]
    fn current_voltage_and_power_all_come_out_right_together() {
        let (bus, mut part) = started();
        // 10 mV over 0.1 ohm is 100 mA; 12 V on the bus; so 1.2 W.
        bus.target(|target| target.model.set_counts(1000, 3000));
        part.fetch(&bus).unwrap();
        assert_eq!(part.get(Channel::ShuntVoltage), Ok(SensorValue::micro(10_000)));
        assert_eq!(part.get(Channel::Voltage), Ok(SensorValue::whole(12)));
        assert_eq!(part.get(Channel::Current), Ok(SensorValue::micro(100_000)));
        assert_eq!(part.get(Channel::Power), Ok(SensorValue::micro(1_200_000)));
    }

    #[test]
    fn negative_current_says_so() {
        let (bus, mut part) = started();
        bus.target(|target| target.model.set_counts(-1000, 3000));
        part.fetch(&bus).unwrap();
        assert_eq!(part.get(Channel::Current), Ok(SensorValue::micro(-100_000)));
    }

    #[test]
    fn it_waits_for_a_conversion_and_overflow_is_not_a_number() {
        let (bus, mut part) = started();
        assert_eq!(part.fetch(&bus), Err(SensorError::Device));
        bus.target(|target| target.model.set_counts(1000, 3000));
        bus.target(|target| target.model.set_overflow(true));
        assert_eq!(part.fetch(&bus), Err(SensorError::Overflow));
    }
}
