//! NXP's PCA9554, an eight-pin GPIO expander on I2C, `nxp,pca9554`, as Zephyr's `gpio_pca_series` has its part:
//! four registers, INPUT, OUTPUT, POLARITY and CONFIG, whose bit is 1 for an input. OUTPUT and CONFIG are kept here
//! as well, as Zephyr's caches them, so that changing one pin is one write and not a read first. An output's level
//! is written before it's made one. The part has no pulls, and its interrupt line, which says only that some input
//! changed, isn't here: QEMU's model has none.

use super::{GpioError, PinConfig, PinTable, Pull};
use crate::i2c::I2cBus;

pub const INPUT: u8 = 0;
pub const OUTPUT: u8 = 1;
pub const POLARITY: u8 = 2;
pub const CONFIG: u8 = 3;

pub const PINS: u8 = 8;

pub struct Pca9554 {
    address: u8,
    pins: PinTable,
    output: u8,
    config: u8,
}

impl Pca9554 {
    pub const fn new(address: u8) -> Self {
        Self {
            address,
            pins: PinTable::new(PINS),
            output: 0xff,
            config: 0xff,
        }
    }

    fn write(&self, bus: &dyn I2cBus, register: u8, value: u8) -> Result<(), GpioError> {
        bus.write(self.address, &[register, value]).map_err(|_| GpioError::Io)
    }

    fn read(&self, bus: &dyn I2cBus, register: u8) -> Result<u8, GpioError> {
        let mut value = [0];
        bus.write_read(self.address, &[register], &mut value)
            .map_err(|_| GpioError::Io)?;
        Ok(value[0])
    }

    /// What the part has, for the caches, and nothing inverted.
    pub fn init(&mut self, bus: &dyn I2cBus) -> Result<(), GpioError> {
        self.output = self.read(bus, OUTPUT)?;
        self.config = self.read(bus, CONFIG)?;
        self.write(bus, POLARITY, 0)
    }

    fn set_output(&mut self, bus: &dyn I2cBus, mask: u8, high: bool) -> Result<(), GpioError> {
        let output = if high { self.output | mask } else { self.output & !mask };
        self.write(bus, OUTPUT, output)?;
        self.output = output;
        Ok(())
    }

    fn set_config(&mut self, bus: &dyn I2cBus, config: u8) -> Result<(), GpioError> {
        self.write(bus, CONFIG, config)?;
        self.config = config;
        Ok(())
    }

    pub fn configure(&mut self, bus: &dyn I2cBus, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        let mask = self.pins.mask(pin)? as u8;
        if config.pull != Pull::None {
            return Err(GpioError::Unsupported);
        }
        match self.pins.apply(pin, config)? {
            Some(level) => {
                self.set_output(bus, mask, level)?;
                self.set_config(bus, self.config & !mask)
            }
            None => self.set_config(bus, self.config | mask),
        }
    }

    pub fn set(&mut self, bus: &dyn I2cBus, pin: u8, active: bool) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)? as u8;
        let level = self.pins.line_level(pin, active)?;
        self.set_output(bus, mask, level)
    }

    pub fn get(&mut self, bus: &dyn I2cBus, pin: u8) -> Result<bool, GpioError> {
        let mask = self.pins.mask(pin)? as u8;
        let level = self.read(bus, INPUT)? & mask != 0;
        self.pins.line_level(pin, level)
    }

    pub fn toggle(&mut self, bus: &dyn I2cBus, pin: u8) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)? as u8;
        self.set_output(bus, mask, self.output & mask == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i2c::{I2cError, I2cMsg};
    use core::cell::RefCell;

    const ADDRESS: u8 = 0x20;

    /// QEMU's `pca9554`: an input pin reads what's outside, an output what it drives, and INPUT is read through
    /// POLARITY. Every write is counted.
    struct Chip {
        regs: RefCell<[u8; 4]>,
        outside: RefCell<u8>,
        writes: RefCell<usize>,
    }

    impl Chip {
        fn new() -> Self {
            Self {
                regs: RefCell::new([0xff, 0xff, 0, 0xff]),
                outside: RefCell::new(0xff),
                writes: RefCell::new(0),
            }
        }

        /// What each pin is at: an output's level, or what drives an input.
        fn pins(&self) -> u8 {
            let regs = self.regs.borrow();
            regs[OUTPUT as usize] & !regs[CONFIG as usize] | *self.outside.borrow() & regs[CONFIG as usize]
        }
    }

    impl I2cBus for Chip {
        fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
            if address != ADDRESS {
                return Err(I2cError::AddressNack);
            }
            let mut pointer = 0;
            for message in messages {
                match message {
                    I2cMsg::Write(data) => {
                        pointer = usize::from(data[0] & 3);
                        if let Some(value) = data.get(1) {
                            self.regs.borrow_mut()[pointer] = *value;
                            *self.writes.borrow_mut() += 1;
                        }
                    }
                    I2cMsg::Read(buffer) => {
                        let regs = *self.regs.borrow();
                        buffer[0] = if pointer == INPUT as usize {
                            self.pins() ^ regs[POLARITY as usize]
                        } else {
                            regs[pointer]
                        };
                    }
                }
            }
            Ok(())
        }
    }

    #[test]
    fn outputs_drive_their_pins_and_inputs_read_theirs() {
        let chip = Chip::new();
        chip.regs.borrow_mut()[POLARITY as usize] = 0xff;
        let mut part = Pca9554::new(ADDRESS);
        part.init(&chip).unwrap();
        assert_eq!(chip.regs.borrow()[POLARITY as usize], 0, "nothing inverted");
        part.configure(&chip, 0, PinConfig::output(false)).unwrap();
        part.configure(&chip, 1, PinConfig::output(true).active_low()).unwrap();
        part.configure(&chip, 2, PinConfig::input()).unwrap();
        assert_eq!(chip.pins() & 0b11, 0);
        part.set(&chip, 0, true).unwrap();
        part.toggle(&chip, 1).unwrap();
        assert_eq!(chip.pins() & 0b11, 0b11);
        assert!(part.get(&chip, 0).unwrap());
        assert!(!part.get(&chip, 1).unwrap());
        *chip.outside.borrow_mut() = 0;
        assert!(!part.get(&chip, 2).unwrap());
        assert_eq!(part.set(&chip, 2, true), Err(GpioError::NotOutput));
        assert_eq!(chip.regs.borrow()[CONFIG as usize], 0xfc);
    }

    #[test]
    fn an_output_is_at_its_level_before_its_made_one() {
        /// Every level pin 3 has as an output, after each write.
        struct Watch(Chip, RefCell<Vec<bool>>);
        impl I2cBus for Watch {
            fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
                self.0.transfer(address, messages)?;
                if self.0.regs.borrow()[CONFIG as usize] & 1 << 3 == 0 {
                    self.1.borrow_mut().push(self.0.pins() & 1 << 3 != 0);
                }
                Ok(())
            }
        }
        let watch = Watch(Chip::new(), RefCell::new(Vec::new()));
        let mut part = Pca9554::new(ADDRESS);
        part.init(&watch).unwrap();
        part.configure(&watch, 3, PinConfig::output(false)).unwrap();
        assert_eq!(*watch.1.borrow(), [false]);
    }

    #[test]
    fn one_pin_changed_is_one_write() {
        let chip = Chip::new();
        let mut part = Pca9554::new(ADDRESS);
        part.init(&chip).unwrap();
        part.configure(&chip, 5, PinConfig::output(false)).unwrap();
        let before = *chip.writes.borrow();
        part.set(&chip, 5, true).unwrap();
        assert_eq!(*chip.writes.borrow(), before + 1);
    }

    #[test]
    fn no_pulls_and_no_part_are_errors() {
        let chip = Chip::new();
        let mut part = Pca9554::new(ADDRESS);
        assert_eq!(
            part.configure(&chip, 0, PinConfig::input().pull(Pull::Up)),
            Err(GpioError::Unsupported)
        );
        assert_eq!(Pca9554::new(0x21).init(&chip), Err(GpioError::Io));
    }

    use std::vec::Vec;
}
