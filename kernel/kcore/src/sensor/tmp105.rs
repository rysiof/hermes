//! TI's TMP105 and TMP75 family of temperature sensors, from its datasheet, and run against QEMU's model.

use super::{Attribute, Channel, SensorError, SensorPart, SensorValue, read_be16, read_u8, write_be16};
use crate::i2c::I2cBus;

const TEMPERATURE: u8 = 0;
const CONFIG: u8 = 1;
const T_LOW: u8 = 2;
const T_HIGH: u8 = 3;

const CONFIG_RESOLUTION_SHIFT: u8 = 5;
const CONFIG_RESOLUTION_MASK: u8 = 3 << CONFIG_RESOLUTION_SHIFT;
const MIN_RESOLUTION: i64 = 9;
const MAX_RESOLUTION: i64 = 12;

/// Temperatures are left justified in 16 bits, whatever the resolution, so each step is this much of a degree.
fn to_value(raw: u16) -> SensorValue {
    SensorValue::ratio(i64::from(raw as i16), 256)
}

fn from_value(value: SensorValue) -> Result<u16, SensorError> {
    let raw = value.as_micro() * 256 / 1_000_000;
    i16::try_from(raw)
        .map(|raw| raw as u16)
        .map_err(|_| SensorError::InvalidValue)
}

pub struct Tmp105 {
    address: u8,
    sample: Option<u16>,
}

impl Tmp105 {
    pub const fn new(address: u8) -> Self {
        Self { address, sample: None }
    }
}

impl SensorPart for Tmp105 {
    /// The part has nothing to identify itself with, so answering on the bus is all there is, and
    /// this makes sure that it's converting, at the resolution it's best at.
    fn init(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        bus.write(self.address, &[CONFIG, CONFIG_RESOLUTION_MASK])?;
        // It keeps its pointer where this leaves it, so a read of the temperature always sets it.
        if read_u8(bus, self.address, CONFIG)? != CONFIG_RESOLUTION_MASK {
            return Err(SensorError::Device);
        }
        Ok(())
    }

    fn fetch(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        self.sample = Some(read_be16(bus, self.address, TEMPERATURE)?);
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        if channel != Channel::AmbientTemp {
            return Err(SensorError::NotSupported);
        }
        Ok(to_value(self.sample.ok_or(SensorError::NoData)?))
    }

    fn set_attribute(
        &mut self,
        bus: &dyn I2cBus,
        channel: Channel,
        attribute: Attribute,
        value: SensorValue,
    ) -> Result<(), SensorError> {
        if channel != Channel::AmbientTemp {
            return Err(SensorError::NotSupported);
        }
        match attribute {
            Attribute::UpperThreshold => write_be16(bus, self.address, T_HIGH, from_value(value)?),
            Attribute::LowerThreshold => write_be16(bus, self.address, T_LOW, from_value(value)?),
            Attribute::Resolution => {
                let bits = value.as_micro() / 1_000_000;
                if !(MIN_RESOLUTION..=MAX_RESOLUTION).contains(&bits) {
                    return Err(SensorError::InvalidValue);
                }
                let code = ((bits - MIN_RESOLUTION) as u8) << CONFIG_RESOLUTION_SHIFT;
                let config = read_u8(bus, self.address, CONFIG)? & !CONFIG_RESOLUTION_MASK;
                bus.write(self.address, &[CONFIG, config | code])?;
                Ok(())
            }
            Attribute::FullScale => Err(SensorError::NotSupported),
        }
    }

    fn get_attribute(
        &mut self,
        bus: &dyn I2cBus,
        channel: Channel,
        attribute: Attribute,
    ) -> Result<SensorValue, SensorError> {
        if channel != Channel::AmbientTemp {
            return Err(SensorError::NotSupported);
        }
        match attribute {
            Attribute::UpperThreshold => Ok(to_value(read_be16(bus, self.address, T_HIGH)?)),
            Attribute::LowerThreshold => Ok(to_value(read_be16(bus, self.address, T_LOW)?)),
            Attribute::Resolution => {
                let code = (read_u8(bus, self.address, CONFIG)? & CONFIG_RESOLUTION_MASK) >> CONFIG_RESOLUTION_SHIFT;
                Ok(SensorValue::whole(MIN_RESOLUTION + i64::from(code)))
            }
            Attribute::FullScale => Err(SensorError::NotSupported),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temperatures_are_as_its_datasheet_tabulates_them() {
        // From the part's table of 12-bit data.
        assert_eq!(to_value(0x7ff0), SensorValue::micro(127_937_500));
        assert_eq!(to_value(0x1900), SensorValue::whole(25));
        assert_eq!(to_value(0x0040), SensorValue::micro(250_000));
        assert_eq!(to_value(0xffc0), SensorValue::micro(-250_000));
        assert_eq!(to_value(0xe700), SensorValue::whole(-25));
        assert_eq!(to_value(0xc900), SensorValue::whole(-55));
    }

    #[test]
    fn a_threshold_goes_there_and_back() {
        assert_eq!(from_value(SensorValue::whole(25)), Ok(0x1900));
        assert_eq!(from_value(SensorValue::whole(-25)), Ok(0xe700));
        assert_eq!(from_value(SensorValue::whole(200)), Err(SensorError::InvalidValue));
    }
}
