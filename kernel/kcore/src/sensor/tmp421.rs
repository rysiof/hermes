//! TI's TMP421 family: a sensor of its own, and up to three remote diodes on it. From its datasheet, and
//! run against QEMU's model.

use super::{Channel, SensorError, SensorPart, SensorValue, read_u8};
use crate::i2c::I2cBus;

const TEMPERATURE_HIGH: u8 = 0x00;
const TEMPERATURE_LOW: u8 = 0x10;
const CONFIG_1: u8 = 0x09;
const CONFIG_2: u8 = 0x0a;
const MANUFACTURER_ID: u8 = 0xfe;
const DEVICE_ID: u8 = 0xff;

const TI: u8 = 0x55;
const CONFIG_EXTENDED_RANGE: u8 = 1 << 2;
/// Which of its channels it measures, from the local one up, in the second configuration register.
const CONFIG_2_ENABLE_SHIFT: u8 = 3;
const CONFIG_2_RESISTANCE_CORRECTION: u8 = 1 << 2;

/// In extended range it reads this much high, so that it can say negative numbers in an unsigned one.
const EXTENDED_OFFSET: i32 = 64 * 256;
/// It has 12 bits, so that's as much of the low byte as means anything.
const LOW_MASK: u8 = 0xf0;

pub struct Tmp421 {
    address: u8,
    device_id: u8,
    /// How many remote diodes this kind of part has.
    remotes: u8,
    extended: bool,
    samples: [Option<i32>; 4],
}

impl Tmp421 {
    /// By its device ID, 0x21, 0x22 or 0x23, each with a remote diode more than the last.
    pub const fn new(address: u8, device_id: u8) -> Self {
        Self {
            address,
            device_id,
            remotes: device_id.saturating_sub(0x20),
            extended: false,
            samples: [None; 4],
        }
    }
}

impl SensorPart for Tmp421 {
    fn init(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        if read_u8(bus, self.address, MANUFACTURER_ID)? != TI
            || read_u8(bus, self.address, DEVICE_ID)? != self.device_id
        {
            return Err(SensorError::WrongPart);
        }
        // All that it has, in the wider range.
        bus.write(self.address, &[CONFIG_1, CONFIG_EXTENDED_RANGE])?;
        let channels = (1u8 << (self.remotes + 1)) - 1;
        bus.write(
            self.address,
            &[
                CONFIG_2,
                channels << CONFIG_2_ENABLE_SHIFT | CONFIG_2_RESISTANCE_CORRECTION,
            ],
        )?;
        self.extended = read_u8(bus, self.address, CONFIG_1)? & CONFIG_EXTENDED_RANGE != 0;
        Ok(())
    }

    fn fetch(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        for channel in 0..=self.remotes {
            let high = read_u8(bus, self.address, TEMPERATURE_HIGH + channel)?;
            let low = read_u8(bus, self.address, TEMPERATURE_LOW + channel)? & LOW_MASK;
            let raw = i32::from(u16::from_be_bytes([high, low]));
            let raw = if self.extended {
                raw - EXTENDED_OFFSET
            } else {
                i32::from(raw as u16 as i16)
            };
            self.samples[usize::from(channel)] = Some(raw);
        }
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        let index = match channel {
            Channel::DieTemp => 0,
            Channel::RemoteTemp(remote) if remote < self.remotes => usize::from(remote) + 1,
            _ => return Err(SensorError::NotSupported),
        };
        let raw = self.samples[index].ok_or(SensorError::NoData)?;
        Ok(SensorValue::ratio(i64::from(raw), 256))
    }
}
