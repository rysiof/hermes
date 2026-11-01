//! Sensirion's SHT3x, of temperature and humidity, with a command to start a measurement, and a CRC
//! after each word. As Zephyr's `sht3xd`, but polled. **This has only ever run against `Emul`**, so it's *model*.

use super::{Channel, SensorError, SensorPart, SensorValue};
use crate::i2c::sim::I2cTarget;
use crate::i2c::{I2cBus, I2cError};

const COMMAND_MEASURE_HIGH: [u8; 2] = [0x24, 0x00];
const COMMAND_SOFT_RESET: [u8; 2] = [0x30, 0xa2];
/// A measurement takes 15 ms at this repeatability, and it just doesn't answer until it's done.
const POLLS: u32 = 1000;

/// CRC-8 as the datasheet gives it: polynomial 0x31, starting at all ones.
pub fn crc(data: &[u8]) -> u8 {
    data.iter().fold(0xff, |crc, byte| {
        (0..8).fold(
            crc ^ byte,
            |crc, _| {
                if crc & 0x80 != 0 { crc << 1 ^ 0x31 } else { crc << 1 }
            },
        )
    })
}

pub struct Sht3x {
    address: u8,
    sample: Option<(u16, u16)>,
}

impl Sht3x {
    pub const fn new(address: u8) -> Self {
        Self { address, sample: None }
    }
}

impl SensorPart for Sht3x {
    fn init(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        bus.write(self.address, &COMMAND_SOFT_RESET)?;
        Ok(())
    }

    fn fetch(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        // A reset takes a moment too, so the first of these may need trying again as well.
        let started = (0..POLLS).find_map(|_| match bus.write(self.address, &COMMAND_MEASURE_HIGH) {
            Err(I2cError::AddressNack) => None,
            other => Some(other),
        });
        started.ok_or(SensorError::Device)??;
        let mut data = [0; 6];
        let read = (0..POLLS).find_map(|_| match bus.read(self.address, &mut data) {
            Err(I2cError::AddressNack) => None,
            other => Some(other),
        });
        read.ok_or(SensorError::Device)??;
        if crc(&data[0..2]) != data[2] || crc(&data[3..5]) != data[5] {
            return Err(SensorError::Device);
        }
        self.sample = Some((
            u16::from_be_bytes([data[0], data[1]]),
            u16::from_be_bytes([data[3], data[4]]),
        ));
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        let (temperature, humidity) = self.sample.ok_or(SensorError::NoData)?;
        match channel {
            Channel::AmbientTemp => Ok(SensorValue::micro(
                -45_000_000 + i64::from(temperature) * 175_000_000 / 65535,
            )),
            Channel::Humidity => Ok(SensorValue::micro(i64::from(humidity) * 100_000_000 / 65535)),
            _ => Err(SensorError::NotSupported),
        }
    }
}

/// From the datasheet: a command in two bytes, after which it doesn't answer its address for a while, or
/// says it has nothing yet.
pub struct Emul {
    address: u8,
    raw: (u16, u16),
    command: [u8; 2],
    command_len: usize,
    out: [u8; 6],
    out_at: usize,
    has_data: bool,
    busy_polls: u32,
    pub measurements: u32,
    pub resets: u32,
    pub corrupt: bool,
}

impl Emul {
    pub const fn new(address: u8) -> Self {
        Self {
            address,
            raw: (0x6666, 0x8000),
            command: [0; 2],
            command_len: 0,
            out: [0; 6],
            out_at: 0,
            has_data: false,
            busy_polls: 0,
            measurements: 0,
            resets: 0,
            corrupt: false,
        }
    }

    pub fn set_raw(&mut self, temperature: u16, humidity: u16) {
        self.raw = (temperature, humidity);
    }

    fn finish_command(&mut self) {
        if self.command == COMMAND_SOFT_RESET {
            self.resets += 1;
            self.has_data = false;
            self.busy_polls = 2;
        } else if self.command == COMMAND_MEASURE_HIGH {
            let [t1, t0] = self.raw.0.to_be_bytes();
            let [h1, h0] = self.raw.1.to_be_bytes();
            self.out = [t1, t0, crc(&[t1, t0]), h1, h0, crc(&[h1, h0])];
            if self.corrupt {
                self.out[1] ^= 1;
            }
            self.out_at = 0;
            self.has_data = true;
            self.busy_polls = 3;
            self.measurements += 1;
        }
    }
}

impl I2cTarget for Emul {
    fn matches(&self, address: u8) -> bool {
        address == self.address
    }

    fn start(&mut self, _address: u8, read: bool) -> bool {
        if self.busy_polls > 0 {
            self.busy_polls -= 1;
            return false;
        }
        self.command_len = 0;
        !read || self.has_data
    }

    fn write(&mut self, byte: u8) -> bool {
        if self.command_len < 2 {
            self.command[self.command_len] = byte;
            self.command_len += 1;
            true
        } else {
            false
        }
    }

    fn read(&mut self) -> u8 {
        let value = self.out.get(self.out_at).copied().unwrap_or(0xff);
        self.out_at += 1;
        value
    }

    fn read_done(&mut self, _acknowledged: bool) {}

    fn end(&mut self, stopped: bool) {
        if stopped && self.command_len == 2 {
            self.command_len = 0;
            self.finish_command();
        }
        if stopped && self.out_at >= 6 {
            self.has_data = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::emul::HostBus;
    use super::*;

    fn started() -> (HostBus<Emul>, Sht3x) {
        let bus = HostBus::new(Emul::new(0x44));
        let mut part = Sht3x::new(0x44);
        part.init(&bus).unwrap();
        (bus, part)
    }

    #[test]
    fn its_crc_is_the_one_in_the_datasheet() {
        // The datasheet's example.
        assert_eq!(crc(&[0xbe, 0xef]), 0x92);
    }

    #[test]
    fn numbers_come_to_what_the_datasheet_makes_them() {
        let (bus, mut part) = started();
        bus.target(|target| target.set_raw(0, 0));
        part.fetch(&bus).unwrap();
        assert_eq!(part.get(Channel::AmbientTemp), Ok(SensorValue::whole(-45)));
        assert_eq!(part.get(Channel::Humidity), Ok(SensorValue::whole(0)));
        bus.target(|target| target.set_raw(65535, 65535));
        part.fetch(&bus).unwrap();
        assert_eq!(part.get(Channel::AmbientTemp), Ok(SensorValue::whole(130)));
        assert_eq!(part.get(Channel::Humidity), Ok(SensorValue::whole(100)));
    }

    #[test]
    fn it_is_reset_and_waited_for_and_each_fetch_is_a_measurement() {
        let (bus, mut part) = started();
        assert_eq!(bus.target(|target| target.resets), 1);
        part.fetch(&bus).unwrap();
        part.fetch(&bus).unwrap();
        assert_eq!(bus.target(|target| target.measurements), 2);
    }

    #[test]
    fn a_word_that_fails_its_crc_is_not_believed() {
        let (bus, mut part) = started();
        part.fetch(&bus).unwrap();
        let good = part.get(Channel::AmbientTemp).unwrap();
        bus.target(|target| target.corrupt = true);
        assert_eq!(part.fetch(&bus), Err(SensorError::Device));
        assert_eq!(part.get(Channel::AmbientTemp), Ok(good));
    }

    #[test]
    fn no_channel_but_these() {
        let (bus, mut part) = started();
        assert_eq!(part.get(Channel::AmbientTemp), Err(SensorError::NoData));
        part.fetch(&bus).unwrap();
        assert_eq!(part.get(Channel::Pressure), Err(SensorError::NotSupported));
    }
}
