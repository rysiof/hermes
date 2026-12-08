//! STM32's GPIO ports, `st,stm32-gpio`, in the layout of the F2, F4, L4 and most since, as Zephyr's `gpio_stm32`;
//! and the EXTI and SYSCFG that give their pins interrupts, as Zephyr's `intc_exti_stm32`.
//!
//! A port has two bits a pin for its mode in MODER and for its pull in PUPDR, one for its output type in OTYPER, and
//! reads its pins' levels from IDR. An output is driven through BSRR, whose low half sets and high half resets, so
//! that no read of ODR and write back can race a handler. EXTI has sixteen lines for the GPIO, one a pin number,
//! and SYSCFG's EXTICR registers say, four bits a line, which port's pin that number is: so only one port at a time
//! can have pin 3 interrupt, and a second asking is told it's busy, as Zephyr's says `-EBUSY`. EXTI only sees
//! edges; a level is `Unsupported`, as on Zephyr's for these series.

use super::{CallbackId, CallbackTable, GpioError, GpioHandler, PinConfig, PinInterrupt, PinTable, Pull, Sense};
use crate::regs::Regs;

pub const MODER: usize = 0x00;
pub const OTYPER: usize = 0x04;
pub const PUPDR: usize = 0x0c;
pub const IDR: usize = 0x10;
pub const ODR: usize = 0x14;
pub const BSRR: usize = 0x18;

const MODE_INPUT: u32 = 0b00;
const MODE_OUTPUT: u32 = 0b01;
const PULL_NONE: u32 = 0b00;
const PULL_UP: u32 = 0b01;
const PULL_DOWN: u32 = 0b10;

/// A port has sixteen pins.
pub const PINS: u8 = 16;

pub struct Stm32Gpio<R> {
    regs: R,
    pins: PinTable,
    callbacks: CallbackTable,
}

impl<R: Regs> Stm32Gpio<R> {
    pub const fn new(regs: R) -> Self {
        Self {
            regs,
            pins: PinTable::new(PINS),
            callbacks: CallbackTable::new(),
        }
    }

    fn field(&mut self, register: usize, pin: u8, value: u32) {
        let shift = u32::from(pin) * 2;
        let old = self.regs.read(register);
        self.regs.write(register, old & !(0b11 << shift) | value << shift);
    }

    fn drive(&mut self, mask: u32, high: bool) {
        self.regs.write(BSRR, if high { mask } else { mask << 16 });
    }

    /// An output's level is in ODR before it's made an output, so that it never drives what it wasn't asked to,
    /// and it's push-pull.
    pub fn configure(&mut self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        let mask = self.pins.mask(pin)?;
        let pull = match config.pull {
            Pull::None => PULL_NONE,
            Pull::Up => PULL_UP,
            Pull::Down => PULL_DOWN,
        };
        match self.pins.apply(pin, config)? {
            Some(level) => {
                self.drive(mask, level);
                let otyper = self.regs.read(OTYPER);
                self.regs.write(OTYPER, otyper & !mask);
                self.field(PUPDR, pin, pull);
                self.field(MODER, pin, MODE_OUTPUT);
            }
            None => {
                self.field(PUPDR, pin, pull);
                self.field(MODER, pin, MODE_INPUT);
            }
        }
        Ok(())
    }

    pub fn set(&mut self, pin: u8, active: bool) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let level = self.pins.line_level(pin, active)?;
        self.drive(mask, level);
        Ok(())
    }

    /// What's on the pin, as IDR has it: an output's too, as its input stage is always on.
    pub fn get(&mut self, pin: u8) -> Result<bool, GpioError> {
        let mask = self.pins.mask(pin)?;
        let level = self.regs.read(IDR) & mask != 0;
        self.pins.line_level(pin, level)
    }

    pub fn toggle(&mut self, pin: u8) -> Result<(), GpioError> {
        let mask = self.pins.output_mask(pin)?;
        let high = self.regs.read(ODR) & mask != 0;
        self.drive(mask, !high);
        Ok(())
    }

    /// What the line has to do for `mode`, by this pin's polarity.
    pub fn sense(&self, pin: u8, mode: PinInterrupt) -> Result<Option<Sense>, GpioError> {
        Ok(mode.sense(self.pins.is_active_low(pin)?))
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

/// EXTI's registers for lines 0 to 31.
pub const IMR1: usize = 0x00;
pub const RTSR1: usize = 0x08;
pub const FTSR1: usize = 0x0c;
pub const PR1: usize = 0x14;
/// SYSCFG's first EXTICR: four lines a register, four bits a line, the port's number.
pub const EXTICR1: usize = 0x08;

/// The lines a port's pins can have.
pub const GPIO_LINES: usize = 16;

/// EXTI, for the lines the GPIO's pins have, and SYSCFG, which says whose they are: `E` is EXTI's registers and
/// `S` SYSCFG's. Which port has each line is kept here as well, as SYSCFG says it whether or not the line's on.
pub struct Exti<E, S> {
    exti: E,
    syscfg: S,
    owners: [Option<u8>; GPIO_LINES],
}

impl<E: Regs, S: Regs> Exti<E, S> {
    pub const fn new(exti: E, syscfg: S) -> Self {
        Self {
            exti,
            syscfg,
            owners: [None; GPIO_LINES],
        }
    }

    fn update(&mut self, register: usize, mask: u32, set: bool) {
        let value = self.exti.read(register);
        self.exti
            .write(register, if set { value | mask } else { value & !mask });
    }

    /// Every GPIO line off, as nothing has asked for one yet.
    pub fn init(&mut self) {
        let all = (1 << GPIO_LINES) - 1;
        self.update(IMR1, all, false);
        self.update(RTSR1, all, false);
        self.update(FTSR1, all, false);
        self.exti.write(PR1, all);
    }

    /// Which port's pin has line `line`, if any's does.
    pub fn owner(&self, line: u8) -> Option<u8> {
        self.owners.get(usize::from(line)).copied().flatten()
    }

    /// Gives line `line` to pin `line` of port `port`, to interrupt as `sense` says, or takes it back with `None`
    /// if that port has it. It's masked while it's changed, and an edge from before is cleared, as it isn't the one
    /// being asked for.
    pub fn configure(&mut self, line: u8, port: u8, sense: Option<Sense>) -> Result<(), GpioError> {
        let index = usize::from(line);
        if index >= GPIO_LINES {
            return Err(GpioError::InvalidPin);
        }
        let mask = 1 << line;
        let Some(sense) = sense else {
            if self.owners[index] == Some(port) {
                self.update(IMR1, mask, false);
                self.update(RTSR1, mask, false);
                self.update(FTSR1, mask, false);
                self.owners[index] = None;
            }
            return Ok(());
        };
        let (rising, falling) = match sense {
            Sense::Edge { high } => (high, !high),
            Sense::BothEdges => (true, true),
            Sense::Level { .. } => return Err(GpioError::Unsupported),
        };
        if matches!(self.owners[index], Some(other) if other != port) {
            return Err(GpioError::Busy);
        }
        self.update(IMR1, mask, false);
        let exticr = EXTICR1 + index / 4 * 4;
        let shift = (index % 4) * 4;
        let old = self.syscfg.read(exticr);
        self.syscfg
            .write(exticr, old & !(0xf << shift) | u32::from(port) << shift);
        self.update(RTSR1, mask, rising);
        self.update(FTSR1, mask, falling);
        self.exti.write(PR1, mask);
        self.owners[index] = Some(port);
        self.update(IMR1, mask, true);
        Ok(())
    }

    /// The lines of `lines` that are on and pending, each cleared, and no others: each handler has its own lines.
    pub fn take_pending(&mut self, lines: u32) -> u32 {
        let found = self.exti.read(PR1) & self.exti.read(IMR1) & lines;
        if found != 0 {
            self.exti.write(PR1, found);
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use std::vec::Vec;

    /// QEMU's `stm32l4x5_gpio`, as its `update_gpio_idr` has it: an output's IDR is its ODR; an input's is what
    /// drives it from outside, or else its pull, or else what it was. Each pin's level goes on to SYSCFG.
    #[derive(Default)]
    struct Port {
        moder: u32,
        otyper: u32,
        pupdr: u32,
        idr: u32,
        odr: u32,
        connected: u32,
        outside: u32,
    }

    impl Port {
        fn settle(&mut self) {
            for pin in 0..16 {
                let bit = 1 << pin;
                let pull = self.pupdr >> (pin * 2) & 0b11;
                let level = if self.moder >> (pin * 2) & 0b11 == MODE_OUTPUT {
                    Some(self.odr & bit != 0)
                } else if self.connected & bit != 0 {
                    Some(self.outside & bit != 0)
                } else {
                    match pull {
                        PULL_UP => Some(true),
                        PULL_DOWN => Some(false),
                        _ => None,
                    }
                };
                if let Some(level) = level {
                    self.idr = if level { self.idr | bit } else { self.idr & !bit };
                }
            }
        }

        fn drive(&mut self, pin: u8, high: bool) {
            self.connected |= 1 << pin;
            self.outside = if high {
                self.outside | 1 << pin
            } else {
                self.outside & !(1 << pin)
            };
            self.settle();
        }
    }

    impl Regs for &mut Port {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                MODER => self.moder,
                OTYPER => self.otyper,
                PUPDR => self.pupdr,
                IDR => self.idr,
                ODR => self.odr,
                BSRR => 0,
                _ => panic!("read of {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                MODER => self.moder = value,
                OTYPER => self.otyper = value,
                PUPDR => self.pupdr = value,
                ODR => self.odr = value & 0xffff,
                // Setting wins over resetting.
                BSRR => self.odr = self.odr & !(value >> 16) | value & 0xffff,
                _ => panic!("write of {offset:#x}"),
            }
            self.settle();
        }
    }

    /// QEMU's `stm32l4x5_exti` and `stm32l4x5_syscfg` for the GPIO's lines: a level passes SYSCFG only from the
    /// port EXTICR names, and EXTI makes a change of it pending if the line's on and watching for that way.
    #[derive(Default)]
    struct Lines {
        imr: u32,
        rtsr: u32,
        ftsr: u32,
        pr: u32,
        levels: u32,
        exticr: [u32; 4],
    }

    impl Lines {
        /// Pin `pin` of port `port` is now at `high`.
        fn pin(&mut self, port: u8, pin: u8, high: bool) {
            let selected = self.exticr[usize::from(pin) / 4] >> (pin % 4 * 4) & 0xf;
            let bit = 1 << pin;
            if selected != u32::from(port) || (self.levels & bit != 0) == high {
                return;
            }
            self.levels ^= bit;
            if self.imr & bit != 0 && (high && self.rtsr & bit != 0 || !high && self.ftsr & bit != 0) {
                self.pr |= bit;
            }
        }
    }

    struct ExtiRegs<'a>(&'a RefCell<Lines>);
    struct SyscfgRegs<'a>(&'a RefCell<Lines>);

    impl Regs for ExtiRegs<'_> {
        fn read(&mut self, offset: usize) -> u32 {
            let lines = self.0.borrow();
            match offset {
                IMR1 => lines.imr,
                RTSR1 => lines.rtsr,
                FTSR1 => lines.ftsr,
                PR1 => lines.pr,
                _ => panic!("read of {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            let mut lines = self.0.borrow_mut();
            match offset {
                IMR1 => lines.imr = value,
                RTSR1 => lines.rtsr = value,
                FTSR1 => lines.ftsr = value,
                PR1 => lines.pr &= !value,
                _ => panic!("write of {offset:#x}"),
            }
        }
    }

    impl Regs for SyscfgRegs<'_> {
        fn read(&mut self, offset: usize) -> u32 {
            self.0.borrow().exticr[(offset - EXTICR1) / 4]
        }

        fn write(&mut self, offset: usize, value: u32) {
            self.0.borrow_mut().exticr[(offset - EXTICR1) / 4] = value & 0xffff;
        }
    }

    fn exti(lines: &RefCell<Lines>) -> Exti<ExtiRegs<'_>, SyscfgRegs<'_>> {
        let mut exti = Exti::new(ExtiRegs(lines), SyscfgRegs(lines));
        exti.init();
        exti
    }

    #[test]
    fn an_output_is_at_its_level_before_its_made_one() {
        let mut model = Port {
            moder: 0xffff_ffff,
            otyper: 0xffff,
            ..Port::default()
        };
        let mut port = Stm32Gpio::new(&mut model);
        port.configure(3, PinConfig::output(true)).unwrap();
        port.configure(4, PinConfig::output(false).active_low()).unwrap();
        assert!(port.get(3).unwrap());
        assert!(!port.get(4).unwrap());
        port.set(4, true).unwrap();
        port.toggle(3).unwrap();
        assert!(!port.get(3).unwrap());
        assert!(port.get(4).unwrap());
        drop(port);
        assert_eq!(model.odr & 0b11000, 0, "pin 4 is active low, and active");
        assert_eq!(model.moder >> 6 & 0b1111, 0b0101);
        assert_eq!(model.otyper & 0b11000, 0, "push-pull");
        assert_eq!(
            model.moder >> 10,
            0xffff_ffff >> 10,
            "its neighbours are left as they were"
        );
    }

    #[test]
    fn an_output_never_drives_another_level_on_the_way() {
        /// Every level pin 5 drives, as an output, after each write.
        struct Watch<'a>(&'a mut Port, Vec<bool>);
        impl Regs for Watch<'_> {
            fn read(&mut self, offset: usize) -> u32 {
                (&mut *self.0).read(offset)
            }
            fn write(&mut self, offset: usize, value: u32) {
                (&mut *self.0).write(offset, value);
                if self.0.moder >> 10 & 0b11 == MODE_OUTPUT {
                    self.1.push(self.0.odr & 1 << 5 != 0);
                }
            }
        }
        let mut model = Port {
            odr: 1 << 5,
            ..Port::default()
        };
        let mut port = Stm32Gpio::new(Watch(&mut model, Vec::new()));
        port.configure(5, PinConfig::output(false)).unwrap();
        assert_eq!(port.regs.1, [false]);
    }

    #[test]
    fn an_input_reads_what_drives_it_and_its_pull() {
        let mut model = Port::default();
        let mut port = Stm32Gpio::new(&mut model);
        port.configure(7, PinConfig::input().pull(Pull::Up)).unwrap();
        port.configure(8, PinConfig::input().pull(Pull::Down)).unwrap();
        assert!(port.get(7).unwrap());
        assert!(!port.get(8).unwrap());
        drop(port);
        assert_eq!(model.pupdr >> 14 & 0b1111, 0b1001);
        model.drive(7, false);
        model.drive(8, true);
        let mut port = Stm32Gpio::new(&mut model);
        assert!(!port.get(7).unwrap());
        assert!(port.get(8).unwrap());
        port.configure(8, PinConfig::input().active_low()).unwrap();
        assert!(!port.get(8).unwrap());
        assert_eq!(port.set(8, true), Err(GpioError::NotOutput));
        assert_eq!(port.configure(16, PinConfig::input()), Err(GpioError::InvalidPin));
    }

    #[test]
    fn a_line_is_its_ports_and_takes_its_edges() {
        let lines = RefCell::new(Lines {
            imr: 0xffff,
            rtsr: 0xffff,
            pr: 0xffff,
            ..Lines::default()
        });
        let mut exti = exti(&lines);
        assert_eq!(lines.borrow().imr & 0xffff, 0);
        assert_eq!(lines.borrow().pr, 0);
        exti.configure(3, 2, Some(Sense::Edge { high: true })).unwrap();
        assert_eq!(lines.borrow().exticr[0], 2 << 12);
        lines.borrow_mut().pin(1, 3, true);
        assert_eq!(exti.take_pending(u32::MAX), 0, "port B's pin 3 isn't port C's");
        lines.borrow_mut().pin(2, 3, true);
        assert_eq!(exti.take_pending(1 << 4), 0, "another line's handler");
        assert_eq!(exti.take_pending(1 << 3), 1 << 3);
        assert_eq!(exti.take_pending(1 << 3), 0, "taken once");
        lines.borrow_mut().pin(2, 3, false);
        assert_eq!(
            exti.take_pending(u32::MAX),
            0,
            "a falling edge, on a line watching for rising ones"
        );
        exti.configure(3, 2, Some(Sense::BothEdges)).unwrap();
        lines.borrow_mut().pin(2, 3, true);
        assert_eq!(exti.take_pending(u32::MAX), 1 << 3);
        lines.borrow_mut().pin(2, 3, false);
        assert_eq!(exti.take_pending(u32::MAX), 1 << 3);
        exti.configure(3, 2, Some(Sense::Edge { high: false })).unwrap();
        lines.borrow_mut().pin(2, 3, true);
        lines.borrow_mut().pin(2, 3, false);
        assert_eq!(exti.take_pending(u32::MAX), 1 << 3);
        assert_eq!(exti.owner(3), Some(2));
    }

    #[test]
    fn a_line_another_port_has_is_busy() {
        let lines = RefCell::new(Lines::default());
        let mut exti = exti(&lines);
        exti.configure(9, 3, Some(Sense::BothEdges)).unwrap();
        assert_eq!(exti.configure(9, 4, Some(Sense::BothEdges)), Err(GpioError::Busy));
        // Turning off what isn't yours leaves it alone.
        exti.configure(9, 4, None).unwrap();
        assert_eq!(exti.owner(9), Some(3));
        assert_eq!(lines.borrow().exticr[2] >> 4 & 0xf, 3);
        lines.borrow_mut().pin(3, 9, true);
        assert_eq!(exti.take_pending(u32::MAX), 1 << 9);
        exti.configure(9, 3, None).unwrap();
        assert_eq!(exti.owner(9), None);
        assert_eq!(lines.borrow().imr, 0);
        exti.configure(9, 4, Some(Sense::Edge { high: true })).unwrap();
        // The line's level is still port D's high, as EXTI keeps it, until port E's pin moves it.
        lines.borrow_mut().pin(3, 9, false);
        lines.borrow_mut().pin(4, 9, false);
        lines.borrow_mut().pin(4, 9, true);
        assert_eq!(exti.take_pending(u32::MAX), 1 << 9);
    }

    #[test]
    fn an_old_edge_isnt_taken_for_a_new_one() {
        let lines = RefCell::new(Lines::default());
        let mut exti = exti(&lines);
        exti.configure(6, 0, Some(Sense::Edge { high: true })).unwrap();
        lines.borrow_mut().pin(0, 6, true);
        exti.configure(6, 0, None).unwrap();
        // Pending from while it was on, and still there: EXTI keeps PR set until it's cleared, masked or not.
        assert_eq!(lines.borrow().pr, 1 << 6);
        exti.configure(6, 0, Some(Sense::Edge { high: false })).unwrap();
        assert_eq!(exti.take_pending(u32::MAX), 0);
    }

    #[test]
    fn levels_arent_edges() {
        let lines = RefCell::new(Lines::default());
        let mut exti = exti(&lines);
        assert_eq!(
            exti.configure(1, 0, Some(Sense::Level { high: true })),
            Err(GpioError::Unsupported)
        );
        assert_eq!(exti.owner(1), None);
        assert_eq!(exti.configure(16, 0, None), Err(GpioError::InvalidPin));
    }

    #[test]
    fn one_handlers_lines_leave_the_others() {
        let lines = RefCell::new(Lines::default());
        let mut exti = exti(&lines);
        for line in [5, 7, 12] {
            exti.configure(line, 1, Some(Sense::Edge { high: true })).unwrap();
            lines.borrow_mut().pin(1, line, true);
        }
        assert_eq!(exti.take_pending(0x3e0), 1 << 5 | 1 << 7);
        assert_eq!(lines.borrow().pr, 1 << 12);
    }
}
