//! The BCM2711's GPIO, `brcm,bcm2711-gpio`, as Zephyr's `gpio_bcm2711`: one block of 58 pins, which the devicetree
//! cuts into banks, each a port of its own from a pin `offset` on. Each pin has three bits of function select in
//! GPFSEL, ten a register, 0 an input and 1 an output; GPSET and GPCLR drive an output's latch high and low by
//! writing ones, two registers each of 32 pins, and GPLEV reads the pins. Pulls are two bits a pin in the
//! BCM2711's own registers from 0xe4, sixteen a register: 1 up, 2 down.
//!
//! GPSET and GPCLR are only ever written, as they read as nothing: Zephyr's reads them back first, which on the
//! hardware is a read of zero and does no harm. Interrupts are `Unsupported`: QEMU models none of the detect
//! registers, so none of that would have been run.

use super::{CallbackId, CallbackTable, GpioError, GpioHandler, PinConfig, PinInterrupt, PinTable, Pull};
use crate::regs::Regs;

pub const GPFSEL0: usize = 0x00;
pub const GPSET0: usize = 0x1c;
pub const GPCLR0: usize = 0x28;
pub const GPLEV0: usize = 0x34;
pub const GPPULL0: usize = 0xe4;

const FSEL_INPUT: u32 = 0b000;
const FSEL_OUTPUT: u32 = 0b001;
const PULL_NONE: u32 = 0b00;
const PULL_UP: u32 = 0b01;
const PULL_DOWN: u32 = 0b10;

/// The block's pins.
pub const PINS: u32 = 58;

pub struct Bcm2711Gpio<R> {
    regs: R,
    offset: u32,
    pins: PinTable,
    callbacks: CallbackTable,
}

impl<R: Regs> Bcm2711Gpio<R> {
    /// The bank of `count` pins from the block's pin `offset`.
    pub const fn new(regs: R, offset: u32, count: u8) -> Self {
        assert!(offset + count as u32 <= PINS, "a bank past the block's 58 pins");
        Self {
            regs,
            offset,
            pins: PinTable::new(count),
            callbacks: CallbackTable::new(),
        }
    }

    /// The block's pin, as its register a word apart from `first` for every `per` pins, and its shift there.
    fn place(&self, pin: u8, first: usize, per: u32, bits: u32) -> (usize, u32) {
        let number = self.offset + u32::from(pin);
        (first + (number / per) as usize * 4, number % per * bits)
    }

    fn field(&mut self, first: usize, per: u32, bits: u32, pin: u8, value: u32) {
        let (register, shift) = self.place(pin, first, per, bits);
        let mask = (1 << bits) - 1;
        let old = self.regs.read(register);
        self.regs.write(register, old & !(mask << shift) | value << shift);
    }

    fn drive(&mut self, pin: u8, high: bool) {
        let (register, shift) = self.place(pin, if high { GPSET0 } else { GPCLR0 }, 32, 1);
        self.regs.write(register, 1 << shift);
    }

    fn level(&mut self, pin: u8) -> bool {
        let (register, shift) = self.place(pin, GPLEV0, 32, 1);
        self.regs.read(register) & 1 << shift != 0
    }

    /// An output's latch is set before it's made one, so that the silicon never drives another level on the way,
    /// where Zephyr's makes it one first, which can drive the old latch for a moment. QEMU's model drives its pin
    /// outside only as the latch changes while it's an output, not as it becomes one, so there a new output's
    /// first level isn't seen outside until it next changes; driving it again after would change nothing either.
    pub fn configure(&mut self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        self.pins.mask(pin)?;
        let pull = match config.pull {
            Pull::None => PULL_NONE,
            Pull::Up => PULL_UP,
            Pull::Down => PULL_DOWN,
        };
        match self.pins.apply(pin, config)? {
            Some(level) => {
                self.drive(pin, level);
                self.field(GPFSEL0, 10, 3, pin, FSEL_OUTPUT);
            }
            None => self.field(GPFSEL0, 10, 3, pin, FSEL_INPUT),
        }
        self.field(GPPULL0, 16, 2, pin, pull);
        Ok(())
    }

    pub fn set(&mut self, pin: u8, active: bool) -> Result<(), GpioError> {
        self.pins.output_mask(pin)?;
        let level = self.pins.line_level(pin, active)?;
        self.drive(pin, level);
        Ok(())
    }

    pub fn get(&mut self, pin: u8) -> Result<bool, GpioError> {
        self.pins.mask(pin)?;
        let level = self.level(pin);
        self.pins.line_level(pin, level)
    }

    pub fn toggle(&mut self, pin: u8) -> Result<(), GpioError> {
        self.pins.output_mask(pin)?;
        let level = self.level(pin);
        self.drive(pin, !level);
        Ok(())
    }

    pub fn interrupt_configure(&mut self, pin: u8, mode: PinInterrupt) -> Result<(), GpioError> {
        self.pins.mask(pin)?;
        match mode {
            PinInterrupt::Disabled => Ok(()),
            _ => Err(GpioError::Unsupported),
        }
    }

    pub fn add_callback(&mut self, pins: u32, handler: GpioHandler, arg: usize) -> Result<CallbackId, GpioError> {
        self.callbacks.add(pins, handler, arg)
    }

    pub fn remove_callback(&mut self, id: CallbackId) -> Result<(), GpioError> {
        self.callbacks.remove(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// QEMU's `bcm2838_gpio`: function selects and pulls as written, and GPLEV the latch GPSET and GPCLR move; a
    /// pin's line outside is driven only while it's an output, and only as the latch changes.
    #[derive(Default)]
    struct Model {
        fsel: [u32; 6],
        lev: [u32; 2],
        pull: [u32; 4],
        /// The output lines, as QEMU raises and lowers them.
        lines: u64,
        /// What each pin's latch was as it became an output, which the silicon drives at once.
        became_outputs: Vec<(u32, bool)>,
    }

    impl Model {
        fn is_output(&self, pin: u32) -> bool {
            self.fsel[(pin / 10) as usize] >> (pin % 10 * 3) & 0b111 == FSEL_OUTPUT
        }

        fn latch(&mut self, bank: usize, value: u32, high: bool) {
            for bit in 0..32 {
                let pin = bank as u32 * 32 + bit;
                if value & 1 << bit != 0 && self.is_output(pin) {
                    self.lines = if high {
                        self.lines | 1 << pin
                    } else {
                        self.lines & !(1 << pin)
                    };
                }
            }
            self.lev[bank] = if high {
                self.lev[bank] | value
            } else {
                self.lev[bank] & !value
            };
        }
    }

    impl Regs for &mut Model {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                0x00..=0x14 => self.fsel[offset / 4],
                GPLEV0 | 0x38 => self.lev[(offset - GPLEV0) / 4],
                0xe4..=0xf0 => self.pull[(offset - GPPULL0) / 4],
                _ => panic!("read of {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                0x00..=0x14 => {
                    let register = offset / 4;
                    for index in 0..10 {
                        let pin = (register * 10 + index) as u32;
                        let was = self.is_output(pin);
                        let old = self.fsel[register];
                        self.fsel[register] = value;
                        if !was && self.is_output(pin) {
                            let latch = self.lev[(pin / 32) as usize] & 1 << (pin % 32) != 0;
                            self.became_outputs.push((pin, latch));
                        }
                        self.fsel[register] = old;
                    }
                    self.fsel[register] = value;
                }
                GPSET0 | 0x20 => self.latch((offset - GPSET0) / 4, value, true),
                GPCLR0 | 0x2c => self.latch((offset - GPCLR0) / 4, value, false),
                0xe4..=0xf0 => self.pull[(offset - GPPULL0) / 4] = value,
                _ => panic!("write of {offset:#x}"),
            }
        }
    }

    #[test]
    fn an_output_drives_its_own_level_from_the_moment_it_is_one() {
        let mut model = Model {
            lev: [1 << 3, 0],
            ..Model::default()
        };
        let mut bank = Bcm2711Gpio::new(&mut model, 0, 28);
        bank.configure(3, PinConfig::output(false)).unwrap();
        bank.configure(4, PinConfig::output(true)).unwrap();
        drop(bank);
        assert_eq!(model.became_outputs, [(3, false), (4, true)]);
    }

    #[test]
    fn outputs_drive_their_lines_and_read_back() {
        let mut model = Model {
            fsel: [0o7777777777; 6],
            ..Model::default()
        };
        let mut bank = Bcm2711Gpio::new(&mut model, 0, 28);
        bank.configure(4, PinConfig::output(true)).unwrap();
        bank.configure(5, PinConfig::output(false)).unwrap();
        bank.set(5, true).unwrap();
        bank.set(4, false).unwrap();
        assert!(!bank.get(4).unwrap());
        assert!(bank.get(5).unwrap());
        bank.toggle(4).unwrap();
        bank.toggle(5).unwrap();
        assert!(bank.get(4).unwrap());
        assert!(!bank.get(5).unwrap());
        drop(bank);
        assert_eq!(model.lines, 1 << 4);
        assert_eq!(model.fsel[0] >> 12 & 0o77, 0o11);
        assert_eq!(
            model.fsel[0] >> 18,
            0o7777,
            "the neighbours' functions are as they were"
        );
    }

    #[test]
    fn a_bank_from_its_offset_and_across_the_second_registers() {
        let mut model = Model::default();
        let mut bank = Bcm2711Gpio::new(&mut model, 28, 18);
        // Each driven after it's an output, as the model shows a line only as its latch changes then.
        bank.configure(2, PinConfig::output(false)).unwrap();
        bank.set(2, true).unwrap();
        bank.configure(6, PinConfig::output(true).active_low()).unwrap();
        bank.set(6, true).unwrap();
        bank.configure(17, PinConfig::output(false)).unwrap();
        bank.set(17, true).unwrap();
        assert!(bank.get(6).unwrap());
        assert_eq!(bank.configure(18, PinConfig::input()), Err(GpioError::InvalidPin));
        drop(bank);
        assert_eq!(model.lines, 1 << 30 | 1 << 45);
        assert_eq!(model.lev, [1 << 30, 1 << 13]);
        assert_eq!(model.fsel[3] & 0o7, FSEL_OUTPUT, "GPIO 30 is GPFSEL3's first");
        assert_eq!(model.fsel[4] >> 15 & 0o7, FSEL_OUTPUT, "GPIO 45 is GPFSEL4's sixth");
    }

    #[test]
    fn pulls_and_inputs() {
        let mut model = Model {
            pull: [0xffff_ffff; 4],
            ..Model::default()
        };
        let mut bank = Bcm2711Gpio::new(&mut model, 0, 28);
        bank.configure(1, PinConfig::input().pull(Pull::Up)).unwrap();
        bank.configure(2, PinConfig::input().pull(Pull::Down)).unwrap();
        bank.configure(17, PinConfig::input()).unwrap();
        assert_eq!(bank.set(1, true), Err(GpioError::NotOutput));
        drop(bank);
        assert_eq!(model.pull[0] & 0b11_11_11, 0b10_01_11);
        assert_eq!(model.pull[1] >> 2 & 0b11, PULL_NONE);
        assert_eq!(model.fsel[0] >> 3 & 0o77, 0);
    }

    #[test]
    fn interrupts_are_unsupported() {
        let mut model = Model::default();
        let mut bank = Bcm2711Gpio::new(&mut model, 0, 28);
        assert_eq!(
            bank.interrupt_configure(3, PinInterrupt::EdgeBoth),
            Err(GpioError::Unsupported)
        );
        bank.interrupt_configure(3, PinInterrupt::Disabled).unwrap();
    }
}
