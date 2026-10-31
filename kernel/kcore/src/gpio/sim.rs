//! A port with no hardware behind it: what `hermes,sim-gpio` is. Tests drive its inputs themselves.
//! The same hand writes this and what's tested against it, so it says nothing about real hardware,
//! only that what's above a port behaves.

use super::{CallbackId, CallbackTable, GpioError, GpioHandler, PinConfig, PinInterrupt, PinMode, PinTable, Pull};

/// What a line settles to with nothing driving it, without being told: the resistor's way, or low.
fn resting_level(pull: Pull) -> bool {
    pull == Pull::Up
}

pub struct SimPort {
    pins: PinTable,
    /// Each line's level.
    levels: u32,
    /// Lines an outsider is holding, and to what, for when a pin stops being an output.
    outside: u32,
    held: u32,
    modes: [PinInterrupt; 32],
    callbacks: CallbackTable,
}

impl SimPort {
    pub const fn new(count: u8) -> Self {
        Self {
            pins: PinTable::new(count),
            levels: 0,
            outside: 0,
            held: 0,
            modes: [PinInterrupt::Disabled; 32],
            callbacks: CallbackTable::new(),
        }
    }

    pub fn count(&self) -> u8 {
        self.pins.count()
    }

    fn level(&self, mask: u32) -> bool {
        self.levels & mask != 0
    }

    fn write_level(&mut self, mask: u32, high: bool) {
        self.levels = if high { self.levels | mask } else { self.levels & !mask };
    }

    /// Whether the pin's interrupt is set off by the line going to a new level.
    fn fires(&self, pin: u8, high: bool, changed: bool) -> Result<bool, GpioError> {
        let active = self.pins.line_level(pin, high)?;
        Ok(match self.modes[pin as usize] {
            PinInterrupt::Disabled => false,
            PinInterrupt::EdgeBoth => changed,
            PinInterrupt::EdgeToActive => changed && active,
            PinInterrupt::EdgeToInactive => changed && !active,
            PinInterrupt::LevelActive => active,
            PinInterrupt::LevelInactive => !active,
        })
    }

    /// What an outsider does to a line. Returns the pin's bit if that interrupts, for whoever's
    /// listening to be told. An output's line stays where the port is driving it.
    pub fn drive(&mut self, pin: u8, high: bool) -> Result<u32, GpioError> {
        let mask = self.pins.mask(pin)?;
        self.held |= mask;
        self.outside = if high {
            self.outside | mask
        } else {
            self.outside & !mask
        };
        if self.pins.output_mask(pin).is_ok() {
            return Ok(0);
        }
        let changed = self.level(mask) != high;
        self.write_level(mask, high);
        Ok(if self.fires(pin, high, changed)? { mask } else { 0 })
    }

    pub fn configure(&mut self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        let mask = self.pins.mask(pin)?;
        self.modes[pin as usize] = PinInterrupt::Disabled;
        if let Some(level) = self.pins.apply(pin, config)? {
            self.write_level(mask, level);
        } else if config.mode == PinMode::Input {
            let held = self.held & mask != 0;
            let level = if held {
                self.outside & mask != 0
            } else {
                resting_level(config.pull)
            };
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

    pub fn get(&self, pin: u8) -> Result<bool, GpioError> {
        let mask = self.pins.mask(pin)?;
        self.pins.line_level(pin, self.level(mask))
    }

    pub fn toggle(&mut self, pin: u8) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let level = self.level(mask);
        self.write_level(mask, !level);
        Ok(())
    }

    /// Returns the pin's bit if the line is already at a level that interrupts now.
    pub fn interrupt_configure(&mut self, pin: u8, mode: PinInterrupt) -> Result<u32, GpioError> {
        let mask = self.pins.mask(pin)?;
        self.modes[pin as usize] = mode;
        let high = self.level(mask);
        Ok(if self.fires(pin, high, false)? { mask } else { 0 })
    }

    pub fn add_callback(&mut self, pins: u32, handler: GpioHandler, arg: usize) -> Result<CallbackId, GpioError> {
        self.callbacks.add(pins, handler, arg)
    }

    pub fn remove_callback(&mut self, id: CallbackId) -> Result<(), GpioError> {
        self.callbacks.remove(id)
    }

    pub fn call_for(&self, slot: usize, pending: u32) -> Option<(GpioHandler, u32, usize)> {
        self.callbacks.call_for(slot, pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    #[test]
    fn an_edge_fires_once_on_the_way_it_was_asked_for() {
        let mut port = SimPort::new(4);
        port.configure(1, PinConfig::input()).unwrap();
        port.interrupt_configure(1, PinInterrupt::EdgeToActive).unwrap();
        assert_eq!(port.drive(1, true), Ok(1 << 1));
        assert_eq!(port.drive(1, true), Ok(0), "no change, no edge");
        assert_eq!(port.drive(1, false), Ok(0), "the wrong way");
    }

    #[test]
    fn active_low_turns_it_around() {
        let mut port = SimPort::new(4);
        port.configure(0, PinConfig::input().active_low()).unwrap();
        port.drive(0, true).unwrap();
        assert!(!port.get(0).unwrap());
        port.interrupt_configure(0, PinInterrupt::EdgeToActive).unwrap();
        assert_eq!(port.drive(0, false), Ok(1));
        assert!(port.get(0).unwrap());
    }

    #[test]
    fn a_level_already_there_fires_as_soon_as_it_is_asked_for() {
        let mut port = SimPort::new(4);
        port.configure(2, PinConfig::input()).unwrap();
        port.drive(2, true).unwrap();
        assert_eq!(port.interrupt_configure(2, PinInterrupt::LevelActive), Ok(1 << 2));
        assert_eq!(port.interrupt_configure(2, PinInterrupt::LevelInactive), Ok(0));
    }

    #[test]
    fn a_pull_decides_where_an_undriven_input_rests() {
        let mut port = SimPort::new(4);
        port.configure(0, PinConfig::input().pull(Pull::Up)).unwrap();
        assert!(port.get(0).unwrap());
        port.configure(1, PinConfig::input().pull(Pull::Down)).unwrap();
        assert!(!port.get(1).unwrap());
    }

    #[test]
    fn an_output_ignores_the_outside_until_it_stops_being_one() {
        let mut port = SimPort::new(4);
        port.configure(0, PinConfig::output(false)).unwrap();
        assert_eq!(port.drive(0, true), Ok(0));
        assert!(!port.get(0).unwrap());
        port.configure(0, PinConfig::input()).unwrap();
        assert!(port.get(0).unwrap());
    }

    #[test]
    fn random_operations_match_a_list_of_levels() {
        let mut rng = Rng::new(0x51a);
        let mut port = SimPort::new(8);
        let mut model = [false; 8];
        let mut outside = [false; 8];
        let mut output = [true; 8];
        for pin in 0..8 {
            port.configure(pin, PinConfig::output(false)).unwrap();
        }
        for _ in 0..50_000 {
            let pin = rng.below(8) as u8;
            let index = pin as usize;
            match rng.below(5) {
                0 => {
                    let value = rng.below(2) == 0;
                    outside[index] = value;
                    port.drive(pin, value).unwrap();
                    if !output[index] {
                        model[index] = value;
                    }
                }
                1 => {
                    let value = rng.below(2) == 0;
                    let result = port.set(pin, value);
                    if output[index] {
                        result.unwrap();
                        model[index] = value;
                    } else {
                        assert_eq!(result, Err(GpioError::NotOutput));
                    }
                }
                2 => {
                    let result = port.toggle(pin);
                    if output[index] {
                        result.unwrap();
                        model[index] = !model[index];
                    } else {
                        assert_eq!(result, Err(GpioError::NotOutput));
                    }
                }
                3 => {
                    port.configure(pin, PinConfig::input()).unwrap();
                    output[index] = false;
                    // Held from the first `drive`, or resting low if there hasn't been one.
                    model[index] = outside[index];
                }
                _ => {
                    let value = rng.below(2) == 0;
                    port.configure(pin, PinConfig::output(value)).unwrap();
                    output[index] = true;
                    model[index] = value;
                }
            }
            for check in 0..8u8 {
                assert_eq!(port.get(check).unwrap(), model[check as usize]);
            }
        }
    }
}
