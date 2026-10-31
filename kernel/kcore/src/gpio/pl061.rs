//! The ARM PL061, from its technical reference manual. Eight pins, with a data register that takes
//! a mask in its address bits, so that one pin can change without reading the others back.

use super::{CallbackId, CallbackTable, GpioError, GpioHandler, PinConfig, PinInterrupt, PinTable, Pull, Sense};
use crate::regs::Regs;

pub const PINS: u8 = 8;

const DATA: usize = 0x000;
const DIR: usize = 0x400;
const IS: usize = 0x404;
const IBE: usize = 0x408;
const IEV: usize = 0x40c;
const IE: usize = 0x410;
const MIS: usize = 0x418;
const IC: usize = 0x41c;
const AFSEL: usize = 0x420;
const ID: usize = 0xfe0;

/// The bottom byte of its first four identification registers, so part number 0x061 from ARM.
const ID_VALUE: [u32; 4] = [0x61, 0x10, 0x04, 0x00];
const ALL_PINS: u32 = 0xff;

pub struct Pl061<R> {
    regs: R,
    pins: PinTable,
    callbacks: CallbackTable,
}

impl<R: Regs> Pl061<R> {
    pub const fn new(regs: R) -> Self {
        Self {
            regs,
            pins: PinTable::new(PINS),
            callbacks: CallbackTable::new(),
        }
    }

    /// Checks it's really there, and starts with nothing asked of it.
    pub fn init(&mut self) -> Result<(), GpioError> {
        let id = [0, 1, 2, 3].map(|index| self.regs.read(ID + index * 4) & 0xff);
        if id != ID_VALUE {
            return Err(GpioError::Unsupported);
        }
        self.regs.write(IE, 0);
        self.regs.write(IC, ALL_PINS);
        self.regs.write(AFSEL, 0);
        Ok(())
    }

    fn update(&mut self, register: usize, mask: u32, set: bool) {
        let value = self.regs.read(register);
        self.regs
            .write(register, if set { value | mask } else { value & !mask });
    }

    /// The pin's data register, through the mask in its address.
    fn data_at(mask: u32) -> usize {
        DATA + ((mask as usize) << 2)
    }

    pub fn configure(&mut self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        self.pins.mask(pin)?;
        // Its pins have no pull resistors of their own: that's up to the board, or the SoC.
        if config.pull != Pull::None {
            return Err(GpioError::Unsupported);
        }
        let mask = self.pins.mask(pin)?;
        self.update(IE, mask, false);
        match self.pins.apply(pin, config)? {
            Some(level) => {
                // Twice, as in Linux's driver: it doesn't take a level until the pin is an output,
                // but where it does, this keeps the pin from starting at the old one.
                let value = if level { mask } else { 0 };
                self.regs.write(Self::data_at(mask), value);
                self.update(DIR, mask, true);
                self.regs.write(Self::data_at(mask), value);
            }
            None => self.update(DIR, mask, false),
        }
        Ok(())
    }

    pub fn set(&mut self, pin: u8, active: bool) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let level = self.pins.line_level(pin, active)?;
        self.regs.write(Self::data_at(mask), if level { mask } else { 0 });
        Ok(())
    }

    pub fn get(&mut self, pin: u8) -> Result<bool, GpioError> {
        let mask = self.pins.mask(pin)?;
        let level = self.regs.read(Self::data_at(mask)) & mask != 0;
        self.pins.line_level(pin, level)
    }

    pub fn toggle(&mut self, pin: u8) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let level = self.regs.read(Self::data_at(mask)) & mask != 0;
        self.regs.write(Self::data_at(mask), if level { 0 } else { mask });
        Ok(())
    }

    pub fn interrupt_configure(&mut self, pin: u8, mode: PinInterrupt) -> Result<(), GpioError> {
        let mask = self.pins.mask(pin)?;
        // Off while it changes, as a half-made setting can look like an edge.
        self.update(IE, mask, false);
        let Some(sense) = mode.sense(self.pins.is_active_low(pin)?) else {
            return Ok(());
        };
        let (level, both, high) = match sense {
            Sense::Level { high } => (true, false, high),
            Sense::Edge { high } => (false, false, high),
            Sense::BothEdges => (false, true, false),
        };
        self.update(IS, mask, level);
        self.update(IBE, mask, both);
        self.update(IEV, mask, high);
        // An edge the controller noticed earlier, under whatever setting it had, doesn't count.
        self.regs.write(IC, mask);
        self.update(IE, mask, true);
        Ok(())
    }

    /// What's interrupting, and clears it before anyone is told, so that an edge arriving while they
    /// are being told is kept for next time. A level comes straight back if it's still there.
    pub fn take_pending(&mut self) -> u32 {
        let pending = self.regs.read(MIS) & ALL_PINS;
        if pending != 0 {
            self.regs.write(IC, pending);
        }
        pending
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

    /// A PL061 as its reference manual has it, with the lines outside it to wiggle.
    #[derive(Default)]
    struct Model {
        data: u32,
        external: u32,
        dir: u32,
        is: u32,
        ibe: u32,
        iev: u32,
        ie: u32,
        ris: u32,
        last: u32,
    }

    impl Model {
        fn line(&self) -> u32 {
            (self.data & self.dir) | (self.external & !self.dir)
        }

        fn drive(&mut self, pin: u8, high: bool) {
            let mask = 1 << pin;
            self.external = if high {
                self.external | mask
            } else {
                self.external & !mask
            };
            self.settle();
        }

        /// The controller only watches inputs for edges, including one that has just become an input.
        fn settle(&mut self) {
            let line = self.line();
            let changed = (self.last ^ line) & !self.dir & !self.is;
            self.ris |= changed & (self.ibe | !(line ^ self.iev)) & ALL_PINS;
            self.last = line;
        }

        /// A level latches for as long as it's there, whatever's been cleared.
        fn levels(&self) -> u32 {
            !(self.line() ^ self.iev) & self.is & ALL_PINS
        }

        fn raised(&self) -> u32 {
            (self.ris | self.levels()) & self.ie
        }
    }

    impl Regs for Model {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                0..=0x3ff => self.line() & (offset as u32 >> 2),
                DIR => self.dir,
                IS => self.is,
                IBE => self.ibe,
                IEV => self.iev,
                IE => self.ie,
                MIS => self.raised(),
                AFSEL => 0,
                0xfe0 => 0x61,
                0xfe4 => 0x10,
                0xfe8 => 0x04,
                0xfec => 0x00,
                _ => panic!("no register at {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            let value = value & ALL_PINS;
            match offset {
                0..=0x3ff => {
                    // Only outputs take what's written.
                    let mask = (offset as u32 >> 2) & self.dir;
                    self.data = (self.data & !mask) | (value & mask);
                }
                DIR => self.dir = value,
                IS => self.is = value,
                IBE => self.ibe = value,
                IEV => self.iev = value,
                IE => self.ie = value,
                IC => self.ris &= !value,
                AFSEL => assert_eq!(value, 0),
                _ => panic!("no register at {offset:#x}"),
            }
            self.settle();
        }
    }

    impl Regs for &mut Model {
        fn read(&mut self, offset: usize) -> u32 {
            (**self).read(offset)
        }
        fn write(&mut self, offset: usize, value: u32) {
            (**self).write(offset, value);
        }
    }

    #[test]
    fn something_else_at_the_address_is_noticed() {
        struct Empty;
        impl Regs for Empty {
            fn read(&mut self, _: usize) -> u32 {
                0
            }
            fn write(&mut self, _: usize, _: u32) {}
        }
        assert_eq!(Pl061::new(Empty).init(), Err(GpioError::Unsupported));
    }

    #[test]
    fn a_pin_can_change_without_disturbing_the_others() {
        let mut model = Model::default();
        let mut port = Pl061::new(&mut model);
        port.init().unwrap();
        port.configure(1, PinConfig::output(true)).unwrap();
        port.configure(2, PinConfig::output(false)).unwrap();
        port.set(2, true).unwrap();
        port.set(1, false).unwrap();
        assert!(!port.get(1).unwrap());
        assert!(port.get(2).unwrap());
        port.toggle(2).unwrap();
        assert!(!port.get(2).unwrap());
        port.toggle(1).unwrap();
        assert!(port.get(1).unwrap());
    }

    #[test]
    fn pulls_are_refused_rather_than_ignored() {
        let mut model = Model::default();
        let mut port = Pl061::new(&mut model);
        assert_eq!(
            port.configure(0, PinConfig::input().pull(Pull::Up)),
            Err(GpioError::Unsupported)
        );
    }

    #[test]
    fn an_edge_before_the_interrupt_was_set_does_not_count() {
        let mut model = Model::default();
        Pl061::new(&mut model).configure(4, PinConfig::input()).unwrap();
        model.drive(4, true);
        // The manual's RIS latches under the reset setting, of falling edges, so go through one.
        model.drive(4, false);
        assert_eq!(model.ris, 1 << 4);
        let mut port = Pl061::new(&mut model);
        port.interrupt_configure(4, PinInterrupt::EdgeToActive).unwrap();
        assert_eq!(port.take_pending(), 0);
    }

    /// Random operations against pins kept by hand, with what the controller then asserts compared
    /// against the rules for each mode.
    #[test]
    fn random_operations_match_the_rules() {
        for seed in 1..=8 {
            let mut rng = Rng::new(seed * 0x61);
            let mut model = Model::default();
            let mut active_low = [false; PINS as usize];
            let mut output: [Option<bool>; PINS as usize] = [None; PINS as usize];
            let mut level = [false; PINS as usize];
            let mut mode = [PinInterrupt::Disabled; PINS as usize];
            let mut latched = 0u32;
            let mut table = PinTable::new(PINS);
            Pl061::new(&mut model).init().unwrap();
            for _ in 0..20_000 {
                let pin = rng.below(PINS as u64) as u8;
                let index = pin as usize;
                let bit = 1u32 << pin;
                match rng.below(7) {
                    0 => {
                        let low = rng.below(2) == 0;
                        let config = if rng.below(2) == 0 {
                            let initial = rng.below(2) == 0;
                            output[index] = Some(initial != low);
                            PinConfig::output(initial)
                        } else {
                            output[index] = None;
                            PinConfig::input()
                        };
                        let config = if low { config.active_low() } else { config };
                        active_low[index] = low;
                        mode[index] = PinInterrupt::Disabled;
                        latched &= !bit;
                        table.apply(pin, config).unwrap();
                        let mut port = Pl061 {
                            regs: &mut model,
                            pins: PinTable::new(PINS),
                            callbacks: CallbackTable::new(),
                        };
                        port.configure(pin, config).unwrap();
                        // Reconfiguring can make an edge of its own on the line.
                        latched |= pending_after(&model, &mut level, &mode, &output, &active_low);
                    }
                    1 => {
                        let active = rng.below(2) == 0;
                        let mut port = Pl061 {
                            regs: &mut model,
                            pins: table,
                            callbacks: CallbackTable::new(),
                        };
                        match output[index] {
                            Some(_) => {
                                port.set(pin, active).unwrap();
                                output[index] = Some(active != active_low[index]);
                            }
                            None => assert_eq!(port.set(pin, active), Err(GpioError::NotOutput)),
                        }
                        latched |= pending_after(&model, &mut level, &mode, &output, &active_low);
                    }
                    2 => {
                        let mut port = Pl061 {
                            regs: &mut model,
                            pins: table,
                            callbacks: CallbackTable::new(),
                        };
                        match output[index] {
                            Some(driven) => {
                                port.toggle(pin).unwrap();
                                output[index] = Some(!driven);
                            }
                            None => assert_eq!(port.toggle(pin), Err(GpioError::NotOutput)),
                        }
                        latched |= pending_after(&model, &mut level, &mode, &output, &active_low);
                    }
                    3 => {
                        let new = [
                            PinInterrupt::Disabled,
                            PinInterrupt::EdgeToActive,
                            PinInterrupt::EdgeToInactive,
                            PinInterrupt::EdgeBoth,
                            PinInterrupt::LevelActive,
                            PinInterrupt::LevelInactive,
                        ][rng.below(6) as usize];
                        let mut port = Pl061 {
                            regs: &mut model,
                            pins: table,
                            callbacks: CallbackTable::new(),
                        };
                        port.interrupt_configure(pin, new).unwrap();
                        mode[index] = new;
                        latched &= !bit;
                    }
                    4 => {
                        let high = rng.below(2) == 0;
                        model.drive(pin, high);
                        latched |= pending_after(&model, &mut level, &mode, &output, &active_low);
                    }
                    _ => {
                        let mut expected = latched;
                        for candidate in 0..PINS {
                            let i = candidate as usize;
                            let line = level[i];
                            let active = line != active_low[i];
                            match mode[i] {
                                PinInterrupt::LevelActive if active => expected |= 1 << candidate,
                                PinInterrupt::LevelInactive if !active => expected |= 1 << candidate,
                                _ => {}
                            }
                        }
                        let mut port = Pl061 {
                            regs: &mut model,
                            pins: table,
                            callbacks: CallbackTable::new(),
                        };
                        assert_eq!(port.take_pending(), expected, "seed {seed}");
                        latched = 0;
                    }
                }
                let mut port = Pl061 {
                    regs: &mut model,
                    pins: table,
                    callbacks: CallbackTable::new(),
                };
                let expected = level_of(pin, &output, &port);
                assert_eq!(port.get(pin).unwrap(), expected != active_low[index]);
            }
        }
    }

    fn level_of(pin: u8, output: &[Option<bool>], port: &Pl061<&mut Model>) -> bool {
        output[pin as usize].unwrap_or(port.regs.external & 1 << pin != 0)
    }

    /// Which edges the last change of lines makes pending, by the mode each pin is in now. An output
    /// never latches an edge, as the controller only watches its inputs.
    fn pending_after(
        model: &Model,
        levels: &mut [bool; PINS as usize],
        mode: &[PinInterrupt; PINS as usize],
        output: &[Option<bool>; PINS as usize],
        active_low: &[bool; PINS as usize],
    ) -> u32 {
        let mut pending = 0;
        for pin in 0..PINS as usize {
            let high = output[pin].unwrap_or(model.external & 1 << pin != 0);
            let was = levels[pin];
            levels[pin] = high;
            if high == was || output[pin].is_some() {
                continue;
            }
            let active = high != active_low[pin];
            let hit = match mode[pin] {
                PinInterrupt::EdgeBoth => true,
                PinInterrupt::EdgeToActive => active,
                PinInterrupt::EdgeToInactive => !active,
                _ => false,
            };
            if hit {
                pending |= 1 << pin;
            }
        }
        pending
    }
}
