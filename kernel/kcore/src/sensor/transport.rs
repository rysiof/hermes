//! Registers on either bus. Most parts that are on I2C can be on SPI too, with the same registers,
//! and differ only in how an access starts: a part written over `Transport` is the same code on both.
//!
//! `SensorPart` stays as it was, for what's only ever on I2C. `RegisterPart` is for parts written
//! this way, and has room for triggers and batched reads as well.

use super::read::{Decoder, Header};
use super::trigger::{TriggerKind, TriggerSet};
use super::{Attribute, Channel, SensorError, SensorPart, SensorValue};
use crate::i2c::I2cBus;
use crate::spi::{ChipSelect, SpiConfig, SpiController};

/// A part's registers, wherever they are.
pub trait Transport {
    /// Reads `into.len()` registers in a row, from `register` on.
    fn read(&self, register: u8, into: &mut [u8]) -> Result<(), SensorError>;
    fn write(&self, register: u8, value: u8) -> Result<(), SensorError>;

    fn read_u8(&self, register: u8) -> Result<u8, SensorError> {
        let mut value = [0];
        self.read(register, &mut value)?;
        Ok(value[0])
    }
}

/// How a part's datasheet says an access starts, which is all that's different between them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    /// ST's older parts, such as the LIS3DH: on I2C, the top bit of the register's address asks for
    /// the pointer to move on after each byte; on SPI, the top bit is a read and the next one asks.
    /// Without asking, it reads the one register again and again.
    IncrementBit,
    /// Parts whose pointer moves on by itself, such as ST's LSM6DSO and Bosch's BME280. On SPI the
    /// top bit is a read, and seven bits are left of the address, so Bosch's registers from `0x80`
    /// are written with the top bit cleared.
    Plain,
}

/// SPI's read bit, the top one of the first byte.
pub const SPI_READ: u8 = 0x80;
/// ST's SPI bit for moving on, under the read bit.
pub const SPI_INCREMENT: u8 = 0x40;
/// ST's I2C bit for moving on.
pub const I2C_INCREMENT: u8 = 0x80;

/// A part on I2C at its address.
pub struct I2cRegisters<'a> {
    pub bus: &'a dyn I2cBus,
    pub address: u8,
    pub style: Style,
}

impl Transport for I2cRegisters<'_> {
    fn read(&self, register: u8, into: &mut [u8]) -> Result<(), SensorError> {
        let pointer = match self.style {
            Style::IncrementBit if into.len() > 1 => register | I2C_INCREMENT,
            _ => register,
        };
        self.bus.write_read(self.address, &[pointer], into)?;
        Ok(())
    }

    fn write(&self, register: u8, value: u8) -> Result<(), SensorError> {
        self.bus.write(self.address, &[register, value])?;
        Ok(())
    }
}

/// A part on SPI, with its chip select. Each access is one transaction.
pub struct SpiRegisters<'a> {
    pub controller: &'a (dyn SpiController + Sync),
    pub config: SpiConfig,
    pub cs: Option<&'a dyn ChipSelect>,
    pub style: Style,
}

impl Transport for SpiRegisters<'_> {
    fn read(&self, register: u8, into: &mut [u8]) -> Result<(), SensorError> {
        let command = match self.style {
            Style::IncrementBit if into.len() > 1 => SPI_READ | SPI_INCREMENT | register & 0x3f,
            Style::IncrementBit => SPI_READ | register & 0x3f,
            Style::Plain => SPI_READ | register,
        };
        self.controller.transfer(&self.config, self.cs, &[command], &[], into)?;
        Ok(())
    }

    fn write(&self, register: u8, value: u8) -> Result<(), SensorError> {
        let command = match self.style {
            Style::IncrementBit => register & 0x3f,
            Style::Plain => register & !SPI_READ,
        };
        self.controller
            .transfer(&self.config, self.cs, &[command, value], &[], &mut [])?;
        Ok(())
    }
}

/// What's different from one part to another when it's written over `Transport`. Everything past
/// `get` is for parts that have it, and refuses by default.
pub trait RegisterPart {
    /// How the part starts an access, for whoever makes its `Transport`.
    fn style(&self) -> Style;
    /// Checks that the part's what it should be, and gets it going.
    fn init(&mut self, regs: &dyn Transport) -> Result<(), SensorError>;
    fn fetch(&mut self, regs: &dyn Transport) -> Result<(), SensorError>;
    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError>;
    fn set_attribute(
        &mut self,
        _regs: &dyn Transport,
        _channel: Channel,
        _attribute: Attribute,
        _value: SensorValue,
    ) -> Result<(), SensorError> {
        Err(SensorError::NotSupported)
    }
    fn get_attribute(
        &mut self,
        _regs: &dyn Transport,
        _channel: Channel,
        _attribute: Attribute,
    ) -> Result<SensorValue, SensorError> {
        Err(SensorError::NotSupported)
    }

    /// The triggers it can raise its interrupt line for.
    fn triggers(&self) -> TriggerSet {
        TriggerSet::empty()
    }
    /// Has the part raise its line for this, or stop.
    fn enable_trigger(&mut self, _regs: &dyn Transport, _kind: TriggerKind, _on: bool) -> Result<(), SensorError> {
        Err(SensorError::NotSupported)
    }
    /// Which of the triggers it has on are why the line's up, having read and so cleared whatever
    /// it latches. Reading the data is what clears data ready, and that's left to whoever's told.
    fn pending(&mut self, _regs: &dyn Transport) -> Result<TriggerSet, SensorError> {
        Ok(TriggerSet::empty())
    }

    /// Reads what it has, raw, into `out`, which follows a `read::Header` in the caller's buffer, and
    /// says what the header should, apart from the time, which the caller knows and it doesn't.
    fn read_raw(&mut self, _regs: &dyn Transport, _out: &mut [u8]) -> Result<Header, SensorError> {
        Err(SensorError::NotSupported)
    }
    fn decoder(&self) -> Option<&'static dyn Decoder> {
        None
    }
    /// How many samples its FIFO interrupts at, or 1 if it isn't batching, for when the newest sample
    /// came. See `read::newest_at`.
    fn watermark(&self) -> u16 {
        1
    }
}

/// A `RegisterPart` on I2C at its address, as the `SensorPart` that the older drivers and tests want.
pub struct OnI2c<P> {
    pub part: P,
    pub address: u8,
}

impl<P: RegisterPart> OnI2c<P> {
    pub const fn new(part: P, address: u8) -> Self {
        Self { part, address }
    }

    pub fn registers<'a>(&self, bus: &'a dyn I2cBus) -> I2cRegisters<'a> {
        I2cRegisters {
            bus,
            address: self.address,
            style: self.part.style(),
        }
    }
}

impl<P: RegisterPart> SensorPart for OnI2c<P> {
    fn init(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        let regs = self.registers(bus);
        self.part.init(&regs)
    }

    fn fetch(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError> {
        let regs = self.registers(bus);
        self.part.fetch(&regs)
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        self.part.get(channel)
    }

    fn set_attribute(
        &mut self,
        bus: &dyn I2cBus,
        channel: Channel,
        attribute: Attribute,
        value: SensorValue,
    ) -> Result<(), SensorError> {
        let regs = self.registers(bus);
        self.part.set_attribute(&regs, channel, attribute, value)
    }

    fn get_attribute(
        &mut self,
        bus: &dyn I2cBus,
        channel: Channel,
        attribute: Attribute,
    ) -> Result<SensorValue, SensorError> {
        let regs = self.registers(bus);
        self.part.get_attribute(&regs, channel, attribute)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spi::SpiError;
    use std::sync::Mutex;
    use std::vec::Vec;

    /// What went out, transaction by transaction.
    struct Recorder(Mutex<Vec<Vec<u8>>>);

    impl SpiController for Recorder {
        fn transfer(
            &self,
            _config: &SpiConfig,
            _cs: Option<&dyn ChipSelect>,
            command: &[u8],
            out: &[u8],
            input: &mut [u8],
        ) -> Result<(), SpiError> {
            let mut sent: Vec<u8> = command.to_vec();
            sent.extend_from_slice(out);
            self.0.lock().unwrap().push(sent);
            input.fill(0);
            Ok(())
        }

        fn transceive(
            &self,
            _: &SpiConfig,
            _: Option<&dyn ChipSelect>,
            _: &[u8],
            _: &mut [u8],
        ) -> Result<(), SpiError> {
            Err(SpiError::Unsupported)
        }
    }

    fn sent(style: Style, f: impl FnOnce(&SpiRegisters)) -> Vec<Vec<u8>> {
        let recorder = Recorder(Mutex::new(Vec::new()));
        let regs = SpiRegisters {
            controller: &recorder,
            config: SpiConfig::new(1_000_000),
            cs: None,
            style,
        };
        f(&regs);
        recorder.0.into_inner().unwrap()
    }

    #[test]
    fn st_asks_to_move_on_only_for_more_than_one() {
        let out = sent(Style::IncrementBit, |regs| {
            regs.read(0x28, &mut [0; 6]).unwrap();
            regs.read(0x0f, &mut [0]).unwrap();
            regs.write(0x20, 0x57).unwrap();
        });
        assert_eq!(out, [std::vec![0xe8], std::vec![0x8f], std::vec![0x20, 0x57]]);
    }

    #[test]
    fn bosch_writes_with_the_top_bit_cleared_and_reads_with_it_set() {
        let out = sent(Style::Plain, |regs| {
            regs.read(0xd0, &mut [0]).unwrap();
            regs.write(0xf4, 0x25).unwrap();
            regs.read(0x22, &mut [0; 12]).unwrap();
        });
        assert_eq!(out, [std::vec![0xd0], std::vec![0x74, 0x25], std::vec![0xa2]]);
    }
}
