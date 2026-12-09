//! Nordic's GPIO, `nordic,nrf-gpio`, as Zephyr's `gpio_nrfx` drives it, without GPIOTE: a port of 32 pins, each
//! configured whole by its own PIN_CNF, driven by OUTSET and OUTCLR, which take ones and leave the other pins
//! alone, and read from IN. PIN_CNF has the direction in bit 0, the input buffer disconnected by bit 1, the
//! pull in bits 2 and 3 (1 down, 3 up), the drive in bits 8 to 10 (0 is push-pull both ways) and SENSE in bits
//! 16 and 17.
//!
//! An output's input buffer is left connected, which the part allows, so that `get` reads what the pin is, as
//! the part's IN works it out, not the latch: Zephyr's connects it only for a pin that's an input too. Its level
//! goes into OUT before PIN_CNF makes it an output, so it never drives the old one.
//!
//! Interrupts need GPIOTE, of which QEMU's nRF51 has only a placeholder: they're `Unsupported`.

use super::{CallbackId, CallbackTable, GpioError, GpioHandler, PinConfig, PinInterrupt, PinTable, Pull};
use crate::regs::Regs;

pub const OUT: usize = 0x504;
pub const OUTSET: usize = 0x508;
pub const OUTCLR: usize = 0x50c;
pub const IN: usize = 0x510;
pub const PIN_CNF0: usize = 0x700;

pub const CNF_OUTPUT: u32 = 1 << 0;
pub const CNF_INPUT_DISCONNECT: u32 = 1 << 1;
pub const CNF_PULL_SHIFT: u32 = 2;
pub const PULL_NONE: u32 = 0;
pub const PULL_DOWN: u32 = 1;
pub const PULL_UP: u32 = 3;

pub struct NrfGpio<R> {
    regs: R,
    pins: PinTable,
    callbacks: CallbackTable,
}

impl<R: Regs> NrfGpio<R> {
    pub const fn new(regs: R, count: u8) -> Self {
        assert!(count <= 32, "a port has at most 32 pins");
        Self {
            regs,
            pins: PinTable::new(count),
            callbacks: CallbackTable::new(),
        }
    }

    fn drive(&mut self, mask: u32, high: bool) {
        self.regs.write(if high { OUTSET } else { OUTCLR }, mask);
    }

    pub fn configure(&mut self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        let mask = self.pins.mask(pin)?;
        let pull = match config.pull {
            Pull::None => PULL_NONE,
            Pull::Up => PULL_UP,
            Pull::Down => PULL_DOWN,
        };
        let mut cnf = pull << CNF_PULL_SHIFT;
        if let Some(level) = self.pins.apply(pin, config)? {
            self.drive(mask, level);
            cnf |= CNF_OUTPUT;
        }
        self.regs.write(PIN_CNF0 + 4 * usize::from(pin), cnf);
        Ok(())
    }

    pub fn set(&mut self, pin: u8, active: bool) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let level = self.pins.line_level(pin, active)?;
        self.drive(mask, level);
        Ok(())
    }

    pub fn get(&mut self, pin: u8) -> Result<bool, GpioError> {
        let mask = self.pins.mask(pin)?;
        let level = self.regs.read(IN) & mask != 0;
        self.pins.line_level(pin, level)
    }

    /// From the latch, OUT, rather than the pin, which something outside may be holding the other way.
    pub fn toggle(&mut self, pin: u8) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let high = self.regs.read(OUT) & mask != 0;
        self.drive(mask, !high);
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

    /// QEMU's `nrf51_gpio`: OUT, PIN_CNF as written, and IN worked out as its `update_state` does, from what's
    /// driven outside if anything is, or else the pin's own output, or else its pull.
    #[derive(Default)]
    struct Model {
        out: u32,
        cnf: [u32; 32],
        /// Pins driven from outside, and to what.
        outside: u32,
        outside_level: u32,
        /// Each pin's output level as it became an output.
        became_outputs: Vec<(u8, bool)>,
    }

    impl Model {
        fn input(&self) -> u32 {
            let mut input = 0;
            for pin in 0..32 {
                let cnf = self.cnf[pin];
                let bit = 1 << pin;
                let pull = cnf >> CNF_PULL_SHIFT & 3;
                let level = if cnf & CNF_INPUT_DISCONNECT != 0 {
                    false
                } else if self.outside & bit != 0 {
                    self.outside_level & bit != 0
                } else if cnf & CNF_OUTPUT != 0 {
                    self.out & bit != 0
                } else {
                    pull == PULL_UP
                };
                if level {
                    input |= bit;
                }
            }
            input
        }
    }

    impl Regs for &mut Model {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                OUT | OUTSET | OUTCLR => self.out,
                IN => self.input(),
                _ => panic!("read of {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                OUTSET => self.out |= value,
                OUTCLR => self.out &= !value,
                0x700..=0x77c => {
                    let pin = (offset - PIN_CNF0) / 4;
                    if self.cnf[pin] & CNF_OUTPUT == 0 && value & CNF_OUTPUT != 0 {
                        self.became_outputs.push((pin as u8, self.out & 1 << pin != 0));
                    }
                    self.cnf[pin] = value;
                }
                _ => panic!("write of {offset:#x}"),
            }
        }
    }

    #[test]
    fn an_output_drives_its_own_level_from_the_moment_it_is_one() {
        let mut model = Model {
            out: 1 << 3,
            ..Model::default()
        };
        let mut port = NrfGpio::new(&mut model, 32);
        port.configure(3, PinConfig::output(false)).unwrap();
        port.configure(4, PinConfig::output(true)).unwrap();
        port.configure(5, PinConfig::output(true).active_low()).unwrap();
        drop(port);
        assert_eq!(model.became_outputs, [(3, false), (4, true), (5, false)]);
    }

    #[test]
    fn outputs_are_driven_alone_and_read_back_through_the_input() {
        let mut model = Model {
            out: 0xffff_0000,
            ..Model::default()
        };
        let mut port = NrfGpio::new(&mut model, 32);
        port.configure(4, PinConfig::output(true)).unwrap();
        port.configure(5, PinConfig::output(false)).unwrap();
        port.set(5, true).unwrap();
        port.set(4, false).unwrap();
        assert!(!port.get(4).unwrap());
        assert!(port.get(5).unwrap());
        port.toggle(4).unwrap();
        port.toggle(5).unwrap();
        assert!(port.get(4).unwrap());
        assert!(!port.get(5).unwrap());
        assert_eq!(port.set(6, true), Err(GpioError::NotOutput));
        drop(port);
        assert_eq!(model.out, 0xffff_0000 | 1 << 4, "the other pins are as they were");
        assert_eq!(model.cnf[4], CNF_OUTPUT);
    }

    #[test]
    fn a_toggle_goes_from_the_latch_not_from_what_outside_holds() {
        let mut model = Model::default();
        let mut port = NrfGpio::new(&mut model, 32);
        port.configure(7, PinConfig::output(false)).unwrap();
        drop(port);
        model.outside = 1 << 7;
        model.outside_level = 1 << 7;
        let mut port = NrfGpio::new(&mut model, 32);
        port.configure(7, PinConfig::output(false)).unwrap();
        port.toggle(7).unwrap();
        drop(port);
        assert_eq!(model.out & 1 << 7, 1 << 7);
    }

    #[test]
    fn inputs_with_their_pulls_and_what_drives_them() {
        let mut model = Model {
            cnf: [CNF_INPUT_DISCONNECT; 32],
            outside: 1 << 9,
            outside_level: 1 << 9,
            ..Model::default()
        };
        let mut port = NrfGpio::new(&mut model, 32);
        port.configure(1, PinConfig::input().pull(Pull::Up)).unwrap();
        port.configure(2, PinConfig::input().pull(Pull::Down)).unwrap();
        port.configure(9, PinConfig::input().active_low()).unwrap();
        assert!(port.get(1).unwrap());
        assert!(!port.get(2).unwrap());
        assert!(!port.get(9).unwrap());
        drop(port);
        assert_eq!(model.cnf[1], PULL_UP << CNF_PULL_SHIFT);
        assert_eq!(model.cnf[2], PULL_DOWN << CNF_PULL_SHIFT);
        assert_eq!(model.cnf[9], 0, "connected, with no pull");
    }

    #[test]
    fn a_short_port_and_interrupts() {
        let mut model = Model::default();
        let mut port = NrfGpio::new(&mut model, 16);
        assert_eq!(port.configure(16, PinConfig::input()), Err(GpioError::InvalidPin));
        assert_eq!(
            port.interrupt_configure(3, PinInterrupt::EdgeBoth),
            Err(GpioError::Unsupported)
        );
        port.interrupt_configure(3, PinInterrupt::Disabled).unwrap();
    }
}
