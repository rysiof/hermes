//! A port that's nothing but one register of levels, with no interrupts: the MPS2 FPGA's LEDs and
//! buttons, as Zephyr's `arm,mps2-fpgaio-gpio` has them. Its LEDs can only be driven and its buttons
//! only read, which is what `input_only` says.

use super::{GpioError, PinConfig, PinMode, PinTable, Pull};
use crate::regs::Regs;

pub struct Latch<R> {
    regs: R,
    offset: usize,
    input_only: bool,
    pins: PinTable,
}

impl<R: Regs> Latch<R> {
    pub const fn new(regs: R, offset: usize, count: u8, input_only: bool) -> Self {
        Self {
            regs,
            offset,
            input_only,
            pins: PinTable::new(count),
        }
    }

    pub fn count(&self) -> u8 {
        self.pins.count()
    }

    fn write_level(&mut self, mask: u32, level: bool) {
        let value = self.regs.read(self.offset);
        self.regs
            .write(self.offset, if level { value | mask } else { value & !mask });
    }

    pub fn configure(&mut self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        let mask = self.pins.mask(pin)?;
        let is_output = matches!(config.mode, PinMode::Output { .. });
        if config.pull != Pull::None || is_output == self.input_only {
            return Err(GpioError::Unsupported);
        }
        if let Some(level) = self.pins.apply(pin, config)? {
            self.write_level(mask, level);
        }
        Ok(())
    }

    pub fn set(&mut self, pin: u8, active: bool) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let level = self.pins.line_level(pin, active)?;
        self.write_level(mask, level);
        Ok(())
    }

    pub fn get(&mut self, pin: u8) -> Result<bool, GpioError> {
        let mask = self.pins.mask(pin)?;
        self.pins.line_level(pin, self.regs.read(self.offset) & mask != 0)
    }

    pub fn toggle(&mut self, pin: u8) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let level = self.regs.read(self.offset) & mask != 0;
        self.write_level(mask, !level);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    struct Register(u32);

    impl Regs for &mut Register {
        fn read(&mut self, offset: usize) -> u32 {
            assert_eq!(offset, 8);
            self.0
        }
        fn write(&mut self, offset: usize, value: u32) {
            assert_eq!(offset, 8);
            self.0 = value;
        }
    }

    #[test]
    fn leds_cannot_be_inputs_nor_buttons_outputs() {
        let mut register = Register(0);
        let mut leds = Latch::new(&mut register, 8, 2, false);
        assert_eq!(leds.configure(0, PinConfig::input()), Err(GpioError::Unsupported));
        assert_eq!(leds.configure(2, PinConfig::output(false)), Err(GpioError::InvalidPin));
        let mut buttons = Latch::new(&mut register, 8, 2, true);
        assert_eq!(
            buttons.configure(0, PinConfig::output(false)),
            Err(GpioError::Unsupported)
        );
        assert_eq!(
            buttons.configure(0, PinConfig::input().pull(Pull::Up)),
            Err(GpioError::Unsupported)
        );
        buttons.configure(0, PinConfig::input()).unwrap();
        assert_eq!(buttons.set(0, true), Err(GpioError::NotOutput));
    }

    #[test]
    fn random_operations_match_a_list_of_levels() {
        let mut rng = Rng::new(0xf96a);
        let mut register = Register(0);
        let mut model = [false; 4];
        let mut low = [false; 4];
        let mut leds = Latch::new(&mut register, 8, 4, false);
        for pin in 0..4 {
            leds.configure(pin, PinConfig::output(false)).unwrap();
        }
        for _ in 0..10_000 {
            let pin = rng.below(4) as u8;
            let index = pin as usize;
            match rng.below(3) {
                0 => {
                    let value = rng.below(2) == 0;
                    leds.set(pin, value).unwrap();
                    model[index] = value != low[index];
                }
                1 => {
                    leds.toggle(pin).unwrap();
                    model[index] = !model[index];
                }
                _ => {
                    low[index] = rng.below(2) == 0;
                    let config = PinConfig::output(false);
                    leds.configure(pin, if low[index] { config.active_low() } else { config })
                        .unwrap();
                    model[index] = low[index];
                }
            }
            for check in 0..4u8 {
                assert_eq!(leds.get(check).unwrap(), model[check as usize] != low[check as usize]);
            }
        }
        let expected = model
            .iter()
            .enumerate()
            .fold(0, |sum, (pin, level)| sum | u32::from(*level) << pin);
        drop(leds);
        assert_eq!(register.0, expected);
    }
}
