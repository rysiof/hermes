//! ST's LIS3DH accelerometer, as Zephyr's `lis2dh` drives it, in its 12-bit mode. **This has only ever
//! run against `Emul`**, so it's *model*.

use super::emul::RegisterModel;
use super::{Attribute, Channel, SensorError, SensorPart, SensorValue, read_u8};
use crate::i2c::I2cBus;

const WHO_AM_I: u8 = 0x0f;
const CTRL_REG1: u8 = 0x20;
const CTRL_REG4: u8 = 0x23;
const STATUS_REG: u8 = 0x27;
const OUT_X_L: u8 = 0x28;
/// With this on the register's address, its pointer moves on after each byte. It's the only way.
const AUTO_INCREMENT: u8 = 0x80;

const IDENTITY: u8 = 0x33;
const CTRL1_100HZ_ALL_AXES: u8 = 0x57;
const CTRL4_BDU: u8 = 1 << 7;
const CTRL4_HR: u8 = 1 << 3;
const CTRL4_FS_SHIFT: u8 = 4;
const STATUS_ZYXDA: u8 = 1 << 3;
const POLLS: u32 = 1000;

/// For each full scale in g: milli-g per count at 12 bits.
const SCALES: [(i64, i64); 4] = [(2, 1), (4, 2), (8, 4), (16, 12)];

/// The standard one, in millionths of a m/s^2 per milli-g.
const MICRO_MS2_PER_MG: i64 = 9807;

pub struct Lis3dh {
    address: u8,
    scale: usize,
    sample: Option<[i16; 3]>,
}

impl Lis3dh {
    pub const fn new(address: u8) -> Self {
        Self {
            address,
            scale: 0,
            sample: None,
        }
    }

    fn write_ctrl4(&self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        let value = CTRL4_BDU | CTRL4_HR | (self.scale as u8) << CTRL4_FS_SHIFT;
        bus.write(self.address, &[CTRL_REG4, value])?;
        Ok(())
    }
}

impl SensorPart for Lis3dh {
    fn init(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        if read_u8(bus, self.address, WHO_AM_I)? != IDENTITY {
            return Err(SensorError::WrongPart);
        }
        self.write_ctrl4(bus)?;
        bus.write(self.address, &[CTRL_REG1, CTRL1_100HZ_ALL_AXES])?;
        Ok(())
    }

    fn fetch(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        if !(0..POLLS).any(|_| read_u8(bus, self.address, STATUS_REG).is_ok_and(|status| status & STATUS_ZYXDA != 0)) {
            return Err(SensorError::Device);
        }
        let mut out = [0; 6];
        bus.write_read(self.address, &[OUT_X_L | AUTO_INCREMENT], &mut out)?;
        // Left justified, so the bottom four bits of each are nothing in this mode.
        let axis = |at: usize| i16::from_le_bytes([out[at], out[at + 1]]) >> 4;
        self.sample = Some([axis(0), axis(2), axis(4)]);
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        let sample = self.sample.ok_or(SensorError::NoData)?;
        let index = match channel {
            Channel::AccelX => 0,
            Channel::AccelY => 1,
            Channel::AccelZ => 2,
            _ => return Err(SensorError::NotSupported),
        };
        let per_count = SCALES[self.scale].1;
        Ok(SensorValue::micro(
            i64::from(sample[index]) * per_count * MICRO_MS2_PER_MG,
        ))
    }

    /// In m/s^2, up to the next range that can reach it.
    fn set_attribute(
        &mut self,
        bus: &dyn I2cBus,
        channel: Channel,
        attribute: Attribute,
        value: SensorValue,
    ) -> Result<(), SensorError> {
        if attribute != Attribute::FullScale || !matches!(channel, Channel::AccelX | Channel::AccelY | Channel::AccelZ)
        {
            return Err(SensorError::NotSupported);
        }
        let wanted = value.as_micro();
        let scale = SCALES
            .iter()
            .position(|(g, _)| g * 1000 * MICRO_MS2_PER_MG >= wanted)
            .ok_or(SensorError::InvalidValue)?;
        self.scale = scale;
        self.write_ctrl4(bus)
    }
}

/// From the datasheet: a pointer only goes on if it was asked to, in the top bit of the address it was
/// given, and with block data update the top byte of an axis holds until the lower one's been read.
pub struct Emul {
    axes: [i16; 3],
    latched: [i16; 3],
    ctrl1: u8,
    ctrl4: u8,
    data_ready: bool,
    /// How many tries `fetch` makes wait for it, to be sure that it looks.
    ready_after: u32,
    pub torn_reads: u32,
    locked: bool,
}

impl Emul {
    pub const fn new() -> Self {
        Self {
            axes: [0; 3],
            latched: [0; 3],
            ctrl1: 0,
            ctrl4: 0,
            data_ready: false,
            ready_after: 3,
            torn_reads: 0,
            locked: false,
        }
    }

    /// As it would read at 12 bits, as counts.
    pub fn set_counts(&mut self, axes: [i16; 3]) {
        self.axes = axes.map(|axis| axis << 4);
        self.data_ready = true;
        self.ready_after = 3;
    }
}

impl Default for Emul {
    fn default() -> Self {
        Self::new()
    }
}

impl RegisterModel for Emul {
    fn advance(&self, _pointer: u8, first_byte: u8) -> bool {
        first_byte & AUTO_INCREMENT != 0
    }

    fn read_register(&mut self, register: u8) -> u8 {
        match register & !AUTO_INCREMENT {
            WHO_AM_I => IDENTITY,
            CTRL_REG1 => self.ctrl1,
            CTRL_REG4 => self.ctrl4,
            STATUS_REG => {
                if self.ctrl1 & 0xf0 == 0 {
                    return 0;
                }
                if self.ready_after > 0 {
                    self.ready_after -= 1;
                    return 0;
                }
                if self.data_ready { STATUS_ZYXDA } else { 0 }
            }
            offset @ 0x28..=0x2d => {
                let index = usize::from(offset - OUT_X_L);
                if index == 0 && self.ctrl4 & CTRL4_BDU != 0 {
                    self.latched = self.axes;
                    self.locked = true;
                }
                if index % 2 == 1 && !self.locked {
                    self.torn_reads += 1;
                }
                if index == 5 {
                    self.locked = false;
                    self.data_ready = false;
                }
                self.latched[index / 2].to_le_bytes()[index % 2]
            }
            _ => 0,
        }
    }

    fn write_register(&mut self, register: u8, value: u8) {
        match register & !AUTO_INCREMENT {
            CTRL_REG1 => self.ctrl1 = value,
            CTRL_REG4 => self.ctrl4 = value,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::emul::{HostBus, RegisterTarget};
    use super::*;

    fn started() -> (HostBus<RegisterTarget<Emul>>, Lis3dh) {
        let bus = HostBus::new(RegisterTarget::new(Emul::new(), 0x18));
        let mut part = Lis3dh::new(0x18);
        part.init(&bus).unwrap();
        (bus, part)
    }

    #[test]
    fn counts_come_to_acceleration_in_every_axis_and_sign() {
        let (bus, mut part) = started();
        bus.target(|target| target.model.set_counts([1000, -1000, 1]));
        part.fetch(&bus).unwrap();
        assert_eq!(
            part.get(Channel::AccelX),
            Ok(SensorValue::micro(1000 * MICRO_MS2_PER_MG))
        );
        assert_eq!(
            part.get(Channel::AccelY),
            Ok(SensorValue::micro(-1000 * MICRO_MS2_PER_MG))
        );
        assert_eq!(part.get(Channel::AccelZ), Ok(SensorValue::micro(MICRO_MS2_PER_MG)));
    }

    #[test]
    fn a_wider_range_goes_to_the_part_and_changes_what_a_count_is() {
        let (bus, mut part) = started();
        // More than 2 g, so 4 g.
        part.set_attribute(
            &bus,
            Channel::AccelX,
            Attribute::FullScale,
            SensorValue::micro(30_000_000),
        )
        .unwrap();
        assert_eq!(
            bus.target(|target| target.model.ctrl4) & (3 << CTRL4_FS_SHIFT),
            1 << CTRL4_FS_SHIFT
        );
        bus.target(|target| target.model.set_counts([100, 0, 0]));
        part.fetch(&bus).unwrap();
        assert_eq!(
            part.get(Channel::AccelX),
            Ok(SensorValue::micro(200 * MICRO_MS2_PER_MG))
        );
        assert_eq!(
            part.set_attribute(&bus, Channel::AccelX, Attribute::FullScale, SensorValue::whole(1000)),
            Err(SensorError::InvalidValue)
        );
    }

    #[test]
    fn a_sample_is_not_read_before_it_says_it_has_one_nor_without_moving_its_pointer() {
        let (bus, mut part) = started();
        bus.target(|target| target.model.set_counts([1, 2, 3]));
        part.fetch(&bus).unwrap();
        // That there was no tear shows block data update was asked for, and that all six came in one go.
        assert_eq!(bus.target(|target| target.model.torn_reads), 0);
        assert_eq!(part.get(Channel::AccelZ), Ok(SensorValue::micro(3 * MICRO_MS2_PER_MG)));
        // None left.
        assert_eq!(part.fetch(&bus), Err(SensorError::Device));
    }

    #[test]
    fn it_has_to_be_what_it_says() {
        let bus = HostBus::new(RegisterTarget::new(Emul::new(), 0x19));
        assert_eq!(
            Lis3dh::new(0x18).init(&bus),
            Err(SensorError::Bus(crate::i2c::I2cError::AddressNack))
        );
    }
}
