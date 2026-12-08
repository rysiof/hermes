//! SiFive's GPIO, `sifive,gpio0`, as Zephyr's `gpio_sifive`: a register per function, a bit per pin. VALUE is each
//! pin's level as its input sees it, PORT what an output drives, and four kinds of interrupt each have an enable and
//! a pending register, rising and falling edges, and high and low levels, whose pending bits are cleared by writing
//! ones. Each pin has a line of its own to the PLIC. Hardware I/O functions, IOF, are turned off for a pin taken here.

use super::{CallbackId, CallbackTable, GpioError, GpioHandler, PinConfig, PinInterrupt, PinTable, Pull, Sense};
use crate::regs::Regs;

pub const VALUE: usize = 0x00;
pub const INPUT_EN: usize = 0x04;
pub const OUTPUT_EN: usize = 0x08;
pub const PORT: usize = 0x0c;
pub const PUE: usize = 0x10;
pub const RISE_IE: usize = 0x18;
pub const RISE_IP: usize = 0x1c;
pub const FALL_IE: usize = 0x20;
pub const FALL_IP: usize = 0x24;
pub const HIGH_IE: usize = 0x28;
pub const HIGH_IP: usize = 0x2c;
pub const LOW_IE: usize = 0x30;
pub const LOW_IP: usize = 0x34;
pub const IOF_EN: usize = 0x38;
pub const OUT_XOR: usize = 0x40;

/// The four kinds of interrupt, as each's enable and pending registers.
const KINDS: [(usize, usize); 4] = [
    (RISE_IE, RISE_IP),
    (FALL_IE, FALL_IP),
    (HIGH_IE, HIGH_IP),
    (LOW_IE, LOW_IP),
];

pub struct SifiveGpio<R> {
    regs: R,
    pins: PinTable,
    callbacks: CallbackTable,
}

impl<R: Regs> SifiveGpio<R> {
    pub const fn new(regs: R, count: u8) -> Self {
        Self {
            regs,
            pins: PinTable::new(count),
            callbacks: CallbackTable::new(),
        }
    }

    fn all(&self) -> u32 {
        if self.pins.count() >= 32 {
            u32::MAX
        } else {
            (1 << self.pins.count()) - 1
        }
    }

    /// No interrupts enabled or pending, and nothing inverted on the way out.
    pub fn init(&mut self) {
        let all = self.all();
        for (enable, pending) in KINDS {
            self.update(enable, all, false);
            self.regs.write(pending, all);
        }
        self.update(OUT_XOR, all, false);
    }

    fn update(&mut self, register: usize, mask: u32, set: bool) {
        let value = self.regs.read(register);
        self.regs
            .write(register, if set { value | mask } else { value & !mask });
    }

    /// An output's input stays on, as the hardware allows, so that what it drives reads back from VALUE.
    pub fn configure(&mut self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        let mask = self.pins.mask(pin)?;
        if config.pull == Pull::Down {
            return Err(GpioError::Unsupported);
        }
        self.disable_interrupts(mask);
        self.update(IOF_EN, mask, false);
        self.update(PUE, mask, config.pull == Pull::Up);
        match self.pins.apply(pin, config)? {
            Some(level) => {
                self.update(PORT, mask, level);
                self.update(OUTPUT_EN, mask, true);
            }
            None => self.update(OUTPUT_EN, mask, false),
        }
        self.update(INPUT_EN, mask, true);
        Ok(())
    }

    pub fn set(&mut self, pin: u8, active: bool) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let level = self.pins.line_level(pin, active)?;
        self.update(PORT, mask, level);
        Ok(())
    }

    pub fn get(&mut self, pin: u8) -> Result<bool, GpioError> {
        let mask = self.pins.mask(pin)?;
        let level = self.regs.read(VALUE) & mask != 0;
        self.pins.line_level(pin, level)
    }

    pub fn toggle(&mut self, pin: u8) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let port = self.regs.read(PORT);
        self.regs.write(PORT, port ^ mask);
        Ok(())
    }

    fn disable_interrupts(&mut self, mask: u32) {
        for (enable, _) in KINDS {
            self.update(enable, mask, false);
        }
    }

    /// What was pending from before is cleared first, as an edge long gone, or a level held while nobody
    /// looked, isn't what's being asked for.
    pub fn interrupt_configure(&mut self, pin: u8, mode: PinInterrupt) -> Result<(), GpioError> {
        let mask = self.pins.mask(pin)?;
        self.disable_interrupts(mask);
        let Some(sense) = mode.sense(self.pins.is_active_low(pin)?) else {
            return Ok(());
        };
        let enables: &[usize] = match sense {
            Sense::Edge { high: true } => &[RISE_IE],
            Sense::Edge { high: false } => &[FALL_IE],
            Sense::BothEdges => &[RISE_IE, FALL_IE],
            Sense::Level { high: true } => &[HIGH_IE],
            Sense::Level { high: false } => &[LOW_IE],
        };
        for (_, pending) in KINDS {
            self.regs.write(pending, mask);
        }
        for enable in enables {
            self.update(*enable, mask, true);
        }
        Ok(())
    }

    /// The pins of `pins` whose enabled interrupts are pending, each cleared, and no other pin's: each pin has a
    /// line of its own, and a handler on one line that cleared another pin would leave that line pending at the
    /// PLIC with nothing to show for it, which the storm guard would in the end mask. A level still there is pending
    /// again at once, so a handler has to deal with its cause, or turn it off.
    pub fn take_pending(&mut self, pins: u32) -> u32 {
        let mut taken = 0;
        for (enable, pending) in KINDS {
            let found = self.regs.read(pending) & self.regs.read(enable) & pins;
            if found != 0 {
                self.regs.write(pending, found);
                taken |= found;
            }
        }
        taken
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

    /// QEMU's `sifive_gpio`, as its `update_state` has it: a pin's level is what's outside if something drives it,
    /// else its output, else its pull-up; VALUE is that where the input's on; and each kind of pending bit is set
    /// by what it watches for and stays until cleared.
    #[derive(Default)]
    struct Model {
        input_en: u32,
        output_en: u32,
        port: u32,
        pue: u32,
        out_xor: u32,
        iof_en: u32,
        external: u32,
        driven: u32,
        value: u32,
        ie: [u32; 4],
        ip: [u32; 4],
    }

    impl Model {
        fn line(&self) -> u32 {
            (self.external & self.driven)
                | (!self.driven & self.output_en & (self.port ^ self.out_xor))
                | (!self.driven & !self.output_en & self.pue)
        }

        fn settle(&mut self) {
            let value = self.line() & self.input_en;
            self.ip[0] |= value & !self.value;
            self.ip[1] |= !value & self.value;
            self.ip[2] |= value;
            self.ip[3] |= !value;
            self.value = value;
        }

        fn drive(&mut self, pin: u8, high: bool) {
            self.driven |= 1 << pin;
            self.external = if high {
                self.external | 1 << pin
            } else {
                self.external & !(1 << pin)
            };
            self.settle();
        }

        fn raised(&self) -> u32 {
            (0..4).fold(0, |raised, kind| raised | self.ie[kind] & self.ip[kind])
        }
    }

    fn kind(offset: usize) -> Option<(usize, bool)> {
        KINDS.iter().enumerate().find_map(|(index, (enable, pending))| {
            (offset == *enable)
                .then_some((index, true))
                .or((offset == *pending).then_some((index, false)))
        })
    }

    impl Regs for &mut Model {
        fn read(&mut self, offset: usize) -> u32 {
            if let Some((index, enable)) = kind(offset) {
                return if enable { self.ie[index] } else { self.ip[index] };
            }
            match offset {
                VALUE => self.value,
                INPUT_EN => self.input_en,
                OUTPUT_EN => self.output_en,
                PORT => self.port,
                PUE => self.pue,
                IOF_EN => self.iof_en,
                OUT_XOR => self.out_xor,
                _ => panic!("read of {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            if let Some((index, enable)) = kind(offset) {
                if enable {
                    self.ie[index] = value;
                } else {
                    self.ip[index] &= !value;
                }
            } else {
                match offset {
                    INPUT_EN => self.input_en = value,
                    OUTPUT_EN => self.output_en = value,
                    PORT => self.port = value,
                    PUE => self.pue = value,
                    IOF_EN => self.iof_en = value,
                    OUT_XOR => self.out_xor = value,
                    _ => panic!("write of {offset:#x}"),
                }
            }
            self.settle();
        }
    }

    fn gpio(model: &mut Model) -> SifiveGpio<&mut Model> {
        let mut gpio = SifiveGpio::new(model, 32);
        gpio.init();
        gpio
    }

    #[test]
    fn it_starts_with_nothing_enabled_pending_or_inverted() {
        let mut model = Model {
            ie: [1, 2, 4, 8],
            out_xor: 0xff,
            ..Model::default()
        };
        gpio(&mut model);
        assert_eq!(model.ie, [0; 4]);
        assert_eq!(model.out_xor, 0);
        // Low is pending for every pin whose input is off or low, and stays so: it's only ever looked at enabled.
        assert_eq!(model.ip[..3], [0, 0, 0]);
    }

    #[test]
    fn outputs_drive_the_line_and_read_back_and_neighbours_stay() {
        let mut model = Model {
            iof_en: 0xffff_ffff,
            ..Model::default()
        };
        let mut port = gpio(&mut model);
        port.configure(0, PinConfig::output(true)).unwrap();
        port.configure(1, PinConfig::output(false)).unwrap();
        assert!(port.get(0).unwrap());
        assert!(!port.get(1).unwrap());
        port.set(1, true).unwrap();
        port.set(0, false).unwrap();
        assert!(!port.get(0).unwrap());
        assert!(port.get(1).unwrap());
        port.toggle(0).unwrap();
        port.toggle(1).unwrap();
        assert!(port.get(0).unwrap());
        assert!(!port.get(1).unwrap());
        assert_eq!(model.line() & 3, 0b01);
        assert_eq!(model.iof_en & 3, 0, "taken from the I/O functions");
    }

    #[test]
    fn active_low_is_low_on_the_line() {
        let mut model = Model::default();
        let mut port = gpio(&mut model);
        port.configure(2, PinConfig::output(true).active_low()).unwrap();
        assert!(port.get(2).unwrap());
        assert_eq!(model.line() & 1 << 2, 0);
    }

    #[test]
    fn an_input_reads_the_line_and_its_pull_up() {
        let mut model = Model::default();
        let mut port = gpio(&mut model);
        port.configure(5, PinConfig::input().pull(Pull::Up)).unwrap();
        assert!(port.get(5).unwrap(), "the pull-up, with nothing driving");
        port.configure(6, PinConfig::input()).unwrap();
        assert!(!port.get(6).unwrap());
        assert_eq!(
            port.configure(6, PinConfig::input().pull(Pull::Down)),
            Err(GpioError::Unsupported)
        );
    }

    #[test]
    fn edges_and_levels_raise_what_was_asked_and_nothing_else() {
        let mut model = Model::default();
        let mut port = SifiveGpio::new(&mut model, 32);
        port.init();
        port.configure(3, PinConfig::input()).unwrap();
        port.interrupt_configure(3, PinInterrupt::EdgeToActive).unwrap();
        drop(port);
        assert_eq!(model.raised(), 0, "a low input isn't a rising edge");
        model.drive(3, true);
        let mut port = SifiveGpio::new(&mut model, 32);
        assert_eq!(port.take_pending(u32::MAX), 1 << 3);
        assert_eq!(port.take_pending(u32::MAX), 0, "an edge is taken once");
        port.interrupt_configure(3, PinInterrupt::EdgeBoth).unwrap();
        drop(port);
        model.drive(3, false);
        model.drive(3, true);
        let mut port = SifiveGpio::new(&mut model, 32);
        assert_eq!(port.take_pending(u32::MAX), 1 << 3);
        port.interrupt_configure(3, PinInterrupt::LevelInactive).unwrap();
        assert_eq!(port.take_pending(u32::MAX), 0, "it's high");
        drop(port);
        model.drive(3, false);
        let mut port = SifiveGpio::new(&mut model, 32);
        assert_eq!(port.take_pending(u32::MAX), 1 << 3);
        port.interrupt_configure(3, PinInterrupt::Disabled).unwrap();
        drop(port);
        assert_eq!(model.raised(), 0);
        assert_eq!(model.ie, [0; 4]);
    }

    #[test]
    fn one_pins_line_takes_its_own_and_leaves_the_others() {
        let mut model = Model::default();
        let mut port = gpio(&mut model);
        for pin in [1, 2] {
            port.configure(pin, PinConfig::input()).unwrap();
            port.interrupt_configure(pin, PinInterrupt::EdgeToActive).unwrap();
        }
        drop(port);
        model.drive(1, true);
        model.drive(2, true);
        let mut port = SifiveGpio::new(&mut model, 32);
        assert_eq!(port.take_pending(1 << 1), 1 << 1);
        drop(port);
        assert_eq!(
            model.raised(),
            1 << 2,
            "pin 2's line had its interrupt taken by pin 1's"
        );
        let mut port = SifiveGpio::new(&mut model, 32);
        assert_eq!(port.take_pending(1 << 2), 1 << 2);
        assert_eq!(port.take_pending(1 << 1 | 1 << 2), 0);
    }

    #[test]
    fn an_old_edge_isnt_taken_for_a_new_one() {
        let mut model = Model::default();
        let mut port = gpio(&mut model);
        port.configure(4, PinConfig::input()).unwrap();
        drop(port);
        model.drive(4, true);
        model.drive(4, false);
        let mut port = SifiveGpio::new(&mut model, 32);
        port.interrupt_configure(4, PinInterrupt::EdgeToInactive).unwrap();
        assert_eq!(port.take_pending(u32::MAX), 0);
    }

    #[test]
    fn active_low_turns_the_edge_around() {
        let mut model = Model::default();
        let mut port = gpio(&mut model);
        port.configure(7, PinConfig::input().active_low()).unwrap();
        port.interrupt_configure(7, PinInterrupt::EdgeToActive).unwrap();
        drop(port);
        model.drive(7, true);
        assert_eq!(model.raised(), 0);
        model.drive(7, false);
        assert_eq!(model.raised(), 1 << 7);
    }

    #[test]
    fn a_port_refuses_pins_it_hasnt_got() {
        let mut model = Model::default();
        let mut port = SifiveGpio::new(&mut model, 16);
        port.init();
        assert_eq!(port.configure(16, PinConfig::input()), Err(GpioError::InvalidPin));
        assert_eq!(port.set(3, true), Err(GpioError::NotOutput));
    }
}
