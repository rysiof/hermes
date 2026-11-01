//! Batteries, as Zephyr's `fuel_gauge` and `charger` classes have them, in the terms of the Smart Battery
//! Specification on I2C, and with emulators of a gauge and a charger. **This has only ever run against
//! those emulators**, so it's *model*.

use crate::i2c::sim::I2cTarget;
use crate::i2c::{I2cBus, I2cError};

/// Why a battery request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BatteryError {
    Bus(I2cError),
    NotSupported,
    /// A value it can't be told.
    InvalidValue,
}

impl From<I2cError> for BatteryError {
    fn from(error: I2cError) -> Self {
        BatteryError::Bus(error)
    }
}

/// What a gauge can be asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GaugeProperty {
    /// Microvolts.
    Voltage,
    /// Microamps, positive into the battery.
    Current,
    /// Percent.
    RelativeStateOfCharge,
    /// Thousandths of a degree Celsius.
    Temperature,
    /// Microamp-hours.
    RemainingCapacity,
    /// Times it's been round.
    CycleCount,
}

/// A fuel gauge. A device of this class has `&'static dyn FuelGauge` as its `api`.
pub trait FuelGauge: Sync {
    fn get(&self, property: GaugeProperty) -> Result<i64, BatteryError>;
}

/// A charger. A device of this class has `&'static dyn Charger` as its `api`.
pub trait Charger: Sync {
    /// Microamps, to start with.
    fn set_charge_current(&self, microamps: u32) -> Result<(), BatteryError>;
    fn set_charge_voltage(&self, microvolts: u32) -> Result<(), BatteryError>;
    fn charge_current(&self) -> Result<u32, BatteryError>;
    fn charge_voltage(&self) -> Result<u32, BatteryError>;
    /// Whether there's a charger's supply present, by its status.
    fn is_online(&self) -> Result<bool, BatteryError>;
}

const TEMPERATURE: u8 = 0x08;
const VOLTAGE: u8 = 0x09;
const CURRENT: u8 = 0x0a;
const RELATIVE_STATE_OF_CHARGE: u8 = 0x0d;
const REMAINING_CAPACITY: u8 = 0x0f;
const CYCLE_COUNT: u8 = 0x17;
const CHARGING_CURRENT: u8 = 0x14;
const CHARGING_VOLTAGE: u8 = 0x15;
const CHARGER_STATUS: u8 = 0x13;
const STATUS_AC_PRESENT: u16 = 1 << 15;

/// In tenths of a kelvin, on the wire.
const KELVIN_OFFSET_MILLI: i64 = 273_150;

pub fn read_word(bus: &dyn I2cBus, address: u8, command: u8) -> Result<u16, I2cError> {
    let mut bytes = [0; 2];
    bus.write_read(address, &[command], &mut bytes)?;
    Ok(u16::from_le_bytes(bytes))
}

pub fn write_word(bus: &dyn I2cBus, address: u8, command: u8, value: u16) -> Result<(), I2cError> {
    let [low, high] = value.to_le_bytes();
    bus.write(address, &[command, low, high])
}

/// One property, from the bus. Current's signed, and everything else isn't.
pub fn gauge_property(bus: &dyn I2cBus, address: u8, property: GaugeProperty) -> Result<i64, BatteryError> {
    let unsigned = |command| read_word(bus, address, command).map(i64::from);
    Ok(match property {
        GaugeProperty::Voltage => unsigned(VOLTAGE)? * 1000,
        GaugeProperty::Current => i64::from(read_word(bus, address, CURRENT)? as i16) * 1000,
        GaugeProperty::RelativeStateOfCharge => unsigned(RELATIVE_STATE_OF_CHARGE)?,
        GaugeProperty::Temperature => unsigned(TEMPERATURE)? * 100 - KELVIN_OFFSET_MILLI,
        GaugeProperty::RemainingCapacity => unsigned(REMAINING_CAPACITY)? * 1000,
        GaugeProperty::CycleCount => unsigned(CYCLE_COUNT)?,
    })
}

fn to_milli(micro: u32) -> Result<u16, BatteryError> {
    u16::try_from(micro / 1000).map_err(|_| BatteryError::InvalidValue)
}

pub fn set_charge_current(bus: &dyn I2cBus, address: u8, microamps: u32) -> Result<(), BatteryError> {
    Ok(write_word(bus, address, CHARGING_CURRENT, to_milli(microamps)?)?)
}

pub fn set_charge_voltage(bus: &dyn I2cBus, address: u8, microvolts: u32) -> Result<(), BatteryError> {
    Ok(write_word(bus, address, CHARGING_VOLTAGE, to_milli(microvolts)?)?)
}

pub fn charge_current(bus: &dyn I2cBus, address: u8) -> Result<u32, BatteryError> {
    Ok(u32::from(read_word(bus, address, CHARGING_CURRENT)?) * 1000)
}

pub fn charge_voltage(bus: &dyn I2cBus, address: u8) -> Result<u32, BatteryError> {
    Ok(u32::from(read_word(bus, address, CHARGING_VOLTAGE)?) * 1000)
}

pub fn is_online(bus: &dyn I2cBus, address: u8) -> Result<bool, BatteryError> {
    Ok(read_word(bus, address, CHARGER_STATUS)? & STATUS_AC_PRESENT != 0)
}

/// A smart battery from the specification, with words low byte first after a one-byte command.
pub struct SbsEmul {
    address: u8,
    words: [u16; 32],
    command: u8,
    fresh: bool,
    write_low: Option<u8>,
    read_high: Option<u8>,
}

impl SbsEmul {
    pub const fn new(address: u8) -> Self {
        Self {
            address,
            words: [0; 32],
            command: 0,
            fresh: false,
            write_low: None,
            read_high: None,
        }
    }

    pub fn set(&mut self, command: u8, value: u16) {
        self.words[usize::from(command)] = value;
    }

    pub const fn get(&self, command: u8) -> u16 {
        self.words[command as usize]
    }

    /// As it stands: a battery of 3.7 V, half full.
    pub fn example(&mut self) {
        self.set(VOLTAGE, 3700);
        self.set(CURRENT, (-250i16) as u16);
        self.set(RELATIVE_STATE_OF_CHARGE, 50);
        self.set(TEMPERATURE, 2981);
        self.set(REMAINING_CAPACITY, 1500);
        self.set(CYCLE_COUNT, 42);
        self.set(CHARGER_STATUS, STATUS_AC_PRESENT);
    }
}

impl I2cTarget for SbsEmul {
    fn matches(&self, address: u8) -> bool {
        address == self.address
    }

    fn start(&mut self, _address: u8, read: bool) -> bool {
        self.fresh = !read;
        self.write_low = None;
        self.read_high = None;
        true
    }

    fn write(&mut self, byte: u8) -> bool {
        if self.fresh {
            self.fresh = false;
            self.command = byte & 0x1f;
            return true;
        }
        match self.write_low.take() {
            None => self.write_low = Some(byte),
            Some(low) => self.words[usize::from(self.command)] = u16::from_le_bytes([low, byte]),
        }
        true
    }

    fn read(&mut self) -> u8 {
        if let Some(high) = self.read_high.take() {
            return high;
        }
        let [low, high] = self.words[usize::from(self.command)].to_le_bytes();
        self.read_high = Some(high);
        low
    }

    fn read_done(&mut self, _acknowledged: bool) {}

    fn end(&mut self, _stopped: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sensor::emul::HostBus;

    fn bus() -> HostBus<SbsEmul> {
        let mut emul = SbsEmul::new(0x0b);
        emul.example();
        HostBus::new(emul)
    }

    #[test]
    fn each_property_is_in_its_own_units() {
        let bus = bus();
        let get = |property| gauge_property(&bus, 0x0b, property);
        assert_eq!(get(GaugeProperty::Voltage), Ok(3_700_000));
        assert_eq!(get(GaugeProperty::Current), Ok(-250_000));
        assert_eq!(get(GaugeProperty::RelativeStateOfCharge), Ok(50));
        // 298.1 K.
        assert_eq!(get(GaugeProperty::Temperature), Ok(24_950));
        assert_eq!(get(GaugeProperty::RemainingCapacity), Ok(1_500_000));
        assert_eq!(get(GaugeProperty::CycleCount), Ok(42));
    }

    #[test]
    fn a_charger_is_told_and_says_it_back() {
        let bus = bus();
        set_charge_current(&bus, 0x0b, 2_000_000).unwrap();
        set_charge_voltage(&bus, 0x0b, 4_200_000).unwrap();
        assert_eq!(charge_current(&bus, 0x0b), Ok(2_000_000));
        assert_eq!(charge_voltage(&bus, 0x0b), Ok(4_200_000));
        assert_eq!(bus.target(|target| target.get(CHARGING_CURRENT)), 2000);
        assert_eq!(is_online(&bus, 0x0b), Ok(true));
        assert_eq!(
            set_charge_current(&bus, 0x0b, u32::MAX),
            Err(BatteryError::InvalidValue)
        );
    }
}
