//! The magnetometer of ST's LSM303DLHC, from its datasheet and run against QEMU's model. Its registers
//! are big endian, with Z before Y, and its temperature's in eighths of a degree, left justified.

use super::{Attribute, Channel, SensorError, SensorPart, SensorValue, read_u8};
use crate::i2c::I2cBus;

const CRA: u8 = 0x00;
const CRB: u8 = 0x01;
const MR: u8 = 0x02;
const OUT_X_H: u8 = 0x03;
const IRA: u8 = 0x0a;
const TEMP_OUT_H: u8 = 0x31;

const CRA_TEMP_ENABLE: u8 = 1 << 7;
const CRA_RATE_15HZ: u8 = 0b100 << 2;
const CRB_GAIN_SHIFT: u8 = 5;
const MR_CONTINUOUS: u8 = 0;
/// `H`, in ASCII, which is the first of three identifying registers.
const IDENTITY_A: u8 = 0x48;

/// For each gain setting from 1 up: full scale in milligauss, and LSB per gauss in X and Y, then Z.
const GAINS: [(i64, i64, i64); 7] = [
    (1_300, 1100, 980),
    (1_900, 855, 760),
    (2_500, 670, 600),
    (4_000, 450, 400),
    (4_700, 400, 355),
    (5_600, 330, 295),
    (8_100, 230, 205),
];

pub struct Lsm303Mag {
    address: u8,
    /// An index into `GAINS`.
    gain: usize,
    sample: Option<([i16; 3], i16)>,
}

impl Lsm303Mag {
    pub const fn new(address: u8) -> Self {
        Self {
            address,
            gain: 0,
            sample: None,
        }
    }

    fn write_gain(&self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        bus.write(self.address, &[CRB, (self.gain as u8 + 1) << CRB_GAIN_SHIFT])?;
        Ok(())
    }
}

impl SensorPart for Lsm303Mag {
    fn init(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        if read_u8(bus, self.address, IRA)? != IDENTITY_A {
            return Err(SensorError::WrongPart);
        }
        bus.write(self.address, &[CRA, CRA_TEMP_ENABLE | CRA_RATE_15HZ])?;
        self.write_gain(bus)?;
        bus.write(self.address, &[MR, MR_CONTINUOUS])?;
        Ok(())
    }

    fn fetch(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        // All in one go, as reading the first of them keeps the rest from changing.
        let mut out = [0; 6];
        bus.write_read(self.address, &[OUT_X_H], &mut out)?;
        let mut temperature = [0; 2];
        bus.write_read(self.address, &[TEMP_OUT_H], &mut temperature)?;
        let x = i16::from_be_bytes([out[0], out[1]]);
        let z = i16::from_be_bytes([out[2], out[3]]);
        let y = i16::from_be_bytes([out[4], out[5]]);
        self.sample = Some(([x, y, z], i16::from_be_bytes(temperature) >> 4));
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        let (magnetic, temperature) = self.sample.ok_or(SensorError::NoData)?;
        let (_, xy, z) = GAINS[self.gain];
        match channel {
            Channel::MagnX => Ok(SensorValue::ratio(i64::from(magnetic[0]), xy)),
            Channel::MagnY => Ok(SensorValue::ratio(i64::from(magnetic[1]), xy)),
            Channel::MagnZ => Ok(SensorValue::ratio(i64::from(magnetic[2]), z)),
            Channel::DieTemp => Ok(SensorValue::ratio(i64::from(temperature), 8)),
            _ => Err(SensorError::NotSupported),
        }
    }

    /// The smallest range that reaches what's asked for, in gauss, as they're not all the same size.
    fn set_attribute(
        &mut self,
        bus: &dyn I2cBus,
        channel: Channel,
        attribute: Attribute,
        value: SensorValue,
    ) -> Result<(), SensorError> {
        if attribute != Attribute::FullScale || !matches!(channel, Channel::MagnX | Channel::MagnY | Channel::MagnZ) {
            return Err(SensorError::NotSupported);
        }
        let gain = GAINS
            .iter()
            .position(|(full_scale, ..)| full_scale * 1000 >= value.as_micro())
            .ok_or(SensorError::InvalidValue)?;
        self.gain = gain;
        self.write_gain(bus)
    }

    fn get_attribute(
        &mut self,
        _bus: &dyn I2cBus,
        channel: Channel,
        attribute: Attribute,
    ) -> Result<SensorValue, SensorError> {
        if attribute != Attribute::FullScale || !matches!(channel, Channel::MagnX | Channel::MagnY | Channel::MagnZ) {
            return Err(SensorError::NotSupported);
        }
        Ok(SensorValue::milli(GAINS[self.gain].0))
    }
}

#[cfg(test)]
mod tests {
    use super::super::emul::{HostBus, RegisterModel, RegisterTarget};
    use super::*;

    struct Registers([u8; 0x40]);

    impl RegisterModel for Registers {
        fn read_register(&mut self, register: u8) -> u8 {
            self.0[usize::from(register)]
        }
        fn write_register(&mut self, register: u8, value: u8) {
            self.0[usize::from(register)] = value;
        }
    }

    #[test]
    fn its_axes_are_in_the_order_it_keeps_them_with_their_signs_and_its_temperature_is_left_justified() {
        let mut registers = [0; 0x40];
        registers[usize::from(IRA)] = IDENTITY_A;
        let bus = HostBus::new(RegisterTarget::new(Registers(registers), 0x1e));
        let mut part = Lsm303Mag::new(0x1e);
        part.init(&bus).unwrap();
        bus.target(|target| {
            let registers = &mut target.model.0;
            // X, then Z, then Y.
            registers[3..9].copy_from_slice(&[0xfb, 0xb4, 0x03, 0xd4, 0xfd, 0xda]);
            // Minus one degree in eighths, and 4 bits up.
            registers[usize::from(TEMP_OUT_H)..usize::from(TEMP_OUT_H) + 2].copy_from_slice(&[0xff, 0x80]);
        });
        part.fetch(&bus).unwrap();
        assert_eq!(part.get(Channel::MagnX), Ok(SensorValue::whole(-1)));
        assert_eq!(part.get(Channel::MagnY), Ok(SensorValue::micro(-500_000)));
        assert_eq!(part.get(Channel::MagnZ), Ok(SensorValue::whole(1)));
        assert_eq!(part.get(Channel::DieTemp), Ok(SensorValue::whole(-1)));
    }

    #[test]
    fn a_range_is_the_narrowest_that_reaches_it_and_it_goes_on_the_part() {
        let mut registers = [0; 0x40];
        registers[usize::from(IRA)] = IDENTITY_A;
        let bus = HostBus::new(RegisterTarget::new(Registers(registers), 0x1e));
        let mut part = Lsm303Mag::new(0x1e);
        part.init(&bus).unwrap();
        part.set_attribute(&bus, Channel::MagnX, Attribute::FullScale, SensorValue::milli(2000))
            .unwrap();
        // The third, at 2.5 gauss, is numbered 3.
        assert_eq!(
            bus.target(|target| target.model.0[usize::from(CRB)]),
            3 << CRB_GAIN_SHIFT
        );
        assert_eq!(
            part.set_attribute(&bus, Channel::MagnX, Attribute::FullScale, SensorValue::whole(9)),
            Err(SensorError::InvalidValue)
        );
    }
}
