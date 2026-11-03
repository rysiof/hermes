//! The register models of `emul` on SPI rather than I2C, for `hermes,sim-sensor-spi`: the first byte of
//! a transaction says read or write and where, the way the part's datasheet has it, and the rest come
//! or go from there. As with `emul`, the same hand wrote these and the drivers, so **passing against
//! them doesn't say a driver works on a real part**.

use super::emul::RegisterModel;
use super::transport::{SPI_INCREMENT, SPI_READ, Style};
use crate::spi::{SpiConfig, SpiMode};

/// The fastest any of these parts' datasheets allows, which is the same for all three.
pub const MAX_FREQUENCY: u32 = 10_000_000;

/// Whether all three parts can take a transaction like this: modes 0 and 3, at up to 10 MHz. What
/// they'd make of anything else can't be known, so a model takes no part in it.
pub fn acceptable(config: &SpiConfig) -> bool {
    (1..=MAX_FREQUENCY).contains(&config.frequency) && matches!(config.mode, SpiMode::Mode0 | SpiMode::Mode3)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Command,
    Data,
}

/// A `RegisterModel` on the end of a chip select.
pub struct SpiRegisterTarget<M> {
    pub model: M,
    style: Style,
    /// Bosch's: its registers are the top half, the address byte's top bit being the read bit, and
    /// a write is pairs of address and data rather than a run.
    bosch: bool,
    phase: Phase,
    pointer: u8,
    read: bool,
    increment: bool,
}

impl<M: RegisterModel> SpiRegisterTarget<M> {
    pub const fn new(model: M, style: Style) -> Self {
        Self {
            model,
            style,
            bosch: false,
            phase: Phase::Command,
            pointer: 0,
            read: false,
            increment: false,
        }
    }

    pub const fn bosch(model: M) -> Self {
        let mut target = Self::new(model, Style::Plain);
        target.bosch = true;
        target
    }

    /// Chip select's gone active: what comes next is a command.
    pub fn select(&mut self) {
        self.phase = Phase::Command;
    }

    /// One byte each way. While the command goes in, nothing comes out.
    pub fn exchange(&mut self, byte: u8) -> u8 {
        match self.phase {
            Phase::Command => {
                self.read = byte & SPI_READ != 0;
                (self.pointer, self.increment) = match self.style {
                    Style::IncrementBit => (byte & 0x3f, byte & SPI_INCREMENT != 0),
                    Style::Plain if self.bosch => (byte | SPI_READ, true),
                    Style::Plain => (byte & !SPI_READ, true),
                };
                self.phase = Phase::Data;
                0xff
            }
            Phase::Data if self.read => {
                let value = self.model.read_register(self.pointer);
                self.pointer = self.model.next(self.pointer, self.increment);
                value
            }
            Phase::Data => {
                self.model.write_register(self.pointer, byte);
                if self.bosch {
                    self.phase = Phase::Command;
                } else {
                    self.pointer = self.model.next(self.pointer, self.increment);
                }
                0xff
            }
        }
    }

    pub fn deselect(&mut self) {
        self.model.stopped();
        self.phase = Phase::Command;
    }
}

/// The parts `hermes,sim-sensor-spi` has, each on its own chip select, by number.
pub struct SpiParts {
    pub bme280: SpiRegisterTarget<super::bme280::Emul>,
    pub lis3dh: SpiRegisterTarget<super::lis3dh::Emul>,
    pub lsm6dso: SpiRegisterTarget<super::lsm6dso::Emul>,
    selected: Option<u8>,
    /// Transactions that broke the rules: a mode or speed the parts can't take, or more than one
    /// chip selected at once.
    pub violations: u32,
}

pub const BME280_CS: u8 = 0;
pub const LIS3DH_CS: u8 = 1;
pub const LSM6DSO_CS: u8 = 2;
pub const CHIPS: u8 = 3;

impl SpiParts {
    pub const fn new() -> Self {
        Self {
            bme280: SpiRegisterTarget::bosch(super::bme280::Emul::new()),
            lis3dh: SpiRegisterTarget::new(super::lis3dh::Emul::new(), Style::IncrementBit),
            lsm6dso: SpiRegisterTarget::new(super::lsm6dso::Emul::new(), Style::Plain),
            selected: None,
            violations: 0,
        }
    }

    /// The start of a transaction, with which chips' selects are active. With none, nobody answers;
    /// with more than one, they'd fight over the line, so it's counted and nobody answers either.
    pub fn select(&mut self, active: u32, config: &SpiConfig) {
        self.selected = None;
        if active == 0 {
            return;
        }
        if active.count_ones() > 1 || !acceptable(config) {
            self.violations += 1;
            return;
        }
        let chip = active.trailing_zeros() as u8;
        self.selected = Some(chip);
        match chip {
            BME280_CS => self.bme280.select(),
            LIS3DH_CS => self.lis3dh.select(),
            LSM6DSO_CS => self.lsm6dso.select(),
            _ => self.selected = None,
        }
    }

    /// With nobody answering, the line floats high.
    pub fn exchange(&mut self, byte: u8) -> u8 {
        match self.selected {
            Some(BME280_CS) => self.bme280.exchange(byte),
            Some(LIS3DH_CS) => self.lis3dh.exchange(byte),
            Some(LSM6DSO_CS) => self.lsm6dso.exchange(byte),
            _ => 0xff,
        }
    }

    pub fn deselect(&mut self) {
        match self.selected.take() {
            Some(BME280_CS) => self.bme280.deselect(),
            Some(LIS3DH_CS) => self.lis3dh.deselect(),
            Some(LSM6DSO_CS) => self.lsm6dso.deselect(),
            _ => {}
        }
    }

    /// The INT1 pins of the two that have one: the LIS3DH's, then the LSM6DSO's.
    pub fn interrupt_lines(&self) -> [bool; 2] {
        [self.lis3dh.model.int1(), self.lsm6dso.model.int1()]
    }
}

impl Default for SpiParts {
    fn default() -> Self {
        Self::new()
    }
}

/// One part on a controller of its own, as a test on the host wants it.
#[cfg(test)]
pub struct SpiHost<M> {
    target: std::sync::Mutex<SpiRegisterTarget<M>>,
    violations: core::sync::atomic::AtomicU32,
}

#[cfg(test)]
impl<M: RegisterModel + Send> SpiHost<M> {
    pub fn new(target: SpiRegisterTarget<M>) -> Self {
        Self {
            target: std::sync::Mutex::new(target),
            violations: core::sync::atomic::AtomicU32::new(0),
        }
    }

    pub fn target<R>(&self, f: impl FnOnce(&mut SpiRegisterTarget<M>) -> R) -> R {
        f(&mut self.target.lock().unwrap())
    }

    pub fn violations(&self) -> u32 {
        self.violations.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// As a driver would set it up: mode 3, at the parts' fastest.
    pub fn registers(&self, style: Style) -> super::transport::SpiRegisters<'_> {
        super::transport::SpiRegisters {
            controller: self,
            config: SpiConfig::new(MAX_FREQUENCY).mode(SpiMode::Mode3),
            cs: None,
            style,
        }
    }
}

#[cfg(test)]
impl<M: RegisterModel + Send> crate::spi::SpiController for SpiHost<M> {
    fn transfer(
        &self,
        config: &SpiConfig,
        _cs: Option<&dyn crate::spi::ChipSelect>,
        command: &[u8],
        out: &[u8],
        input: &mut [u8],
    ) -> Result<(), crate::spi::SpiError> {
        if !acceptable(config) {
            self.violations.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            input.fill(0xff);
            return Ok(());
        }
        let mut target = self.target.lock().unwrap();
        target.select();
        for byte in command.iter().chain(out) {
            target.exchange(*byte);
        }
        for byte in input.iter_mut() {
            *byte = target.exchange(0);
        }
        target.deselect();
        Ok(())
    }

    fn transceive(
        &self,
        _config: &SpiConfig,
        _cs: Option<&dyn crate::spi::ChipSelect>,
        _tx: &[u8],
        _rx: &mut [u8],
    ) -> Result<(), crate::spi::SpiError> {
        Err(crate::spi::SpiError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_chip_at_a_time_and_only_as_they_can_take_it() {
        let mut parts = SpiParts::new();
        let good = SpiConfig::new(MAX_FREQUENCY).mode(SpiMode::Mode3);
        parts.select(1 << LIS3DH_CS, &good);
        parts.exchange(SPI_READ | 0x0f);
        assert_eq!(parts.exchange(0), 0x33);
        parts.deselect();
        parts.select(1 << LIS3DH_CS | 1 << LSM6DSO_CS, &good);
        parts.exchange(SPI_READ | 0x0f);
        assert_eq!(parts.exchange(0), 0xff);
        parts.deselect();
        parts.select(1 << LSM6DSO_CS, &SpiConfig::new(MAX_FREQUENCY + 1));
        parts.exchange(SPI_READ | 0x0f);
        assert_eq!(parts.exchange(0), 0xff);
        parts.select(1 << LSM6DSO_CS, &SpiConfig::new(1_000_000).mode(SpiMode::Mode1));
        assert_eq!(parts.violations, 3);
        parts.select(1 << LSM6DSO_CS, &good);
        parts.exchange(SPI_READ | 0x0f);
        assert_eq!(parts.exchange(0), 0x6c);
        parts.select(1 << BME280_CS, &SpiConfig::new(1_000_000));
        parts.exchange(SPI_READ | 0x50);
        assert_eq!(parts.exchange(0), 0x60, "0xd0 with the read bit, which is the top one");
        assert_eq!(parts.violations, 3);
    }
}
