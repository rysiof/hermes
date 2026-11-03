//! The ARM PL022 synchronous serial port, as a controller only, from its technical reference manual.
//!
//! Its FIFOs hold eight frames each way, and a frame comes in for each that goes out. Nothing stops it
//! overrunning the receive FIFO but never having more than eight on their way, so that's what this does.

use super::{ChipSelect, SpiConfig, SpiError};
use crate::regs::Regs;

const CR0: usize = 0x00;
const CR1: usize = 0x04;
const DR: usize = 0x08;
const SR: usize = 0x0c;
const CPSR: usize = 0x10;
const IMSC: usize = 0x14;
const MIS: usize = 0x1c;
const ICR: usize = 0x20;
const ID: usize = 0xfe0;

const CR0_FRAME_8_BITS: u32 = 7;
const CR0_SPO: u32 = 1 << 6;
const CR0_SPH: u32 = 1 << 7;
const CR0_SCR_SHIFT: u32 = 8;
const CR1_LBM: u32 = 1 << 0;
const CR1_SSE: u32 = 1 << 1;
const SR_TNF: u32 = 1 << 1;
const SR_RNE: u32 = 1 << 2;
const SR_BSY: u32 = 1 << 4;
const INT_RTIC_RORIC: u32 = 0b11;
/// The transmit FIFO is half empty or less, which is what can be arranged to go off by itself.
const INT_TX: u32 = 1 << 3;

const FIFO_DEPTH: usize = 8;
/// The part number, 0x022, and the maker, ARM, in the bottom byte of its first two ID registers.
const ID_VALUE: [u32; 2] = [0x22, 0x10];

/// How many looks at the status without anything happening, before calling it stuck.
const POLLS: u32 = 1_000_000;

/// Dividers for the highest clock at or below `wanted`: clock / (cpsr * (1 + scr)), with cpsr even
/// from 2 to 254, and scr from 0 to 255. `None` if even the slowest is too fast.
pub fn divisors(clock: u32, wanted: u32) -> Option<(u32, u32)> {
    if wanted == 0 {
        return None;
    }
    let least = clock.div_ceil(wanted);
    let mut best: Option<(u32, u32)> = None;
    for cpsr in (2..=254).step_by(2) {
        let times = least.div_ceil(cpsr).max(1);
        if times > 256 {
            continue;
        }
        if best.is_none_or(|(c, s)| cpsr * times < c * (s + 1)) {
            best = Some((cpsr, times - 1));
        }
    }
    best
}

pub struct Pl022<R> {
    regs: R,
    clock: u32,
    /// What it's set up for now, so as not to do it again for each transaction.
    configured: Option<SpiConfig>,
    suspended: bool,
}

impl<R: Regs> Pl022<R> {
    pub const fn new(regs: R, clock: u32) -> Self {
        Self {
            regs,
            clock,
            configured: None,
            suspended: false,
        }
    }

    /// Checks it's really there, and leaves it off, with nothing able to interrupt.
    pub fn init(&mut self) -> Result<(), SpiError> {
        let id = [0, 1].map(|index| self.regs.read(ID + index * 4) & 0xff);
        if id != ID_VALUE {
            return Err(SpiError::Unsupported);
        }
        self.regs.write(CR1, 0);
        self.regs.write(IMSC, 0);
        self.regs.write(ICR, INT_RTIC_RORIC);
        Ok(())
    }

    fn apply(&mut self, config: &SpiConfig) -> Result<(), SpiError> {
        if self.suspended {
            return Err(SpiError::Suspended);
        }
        if self.configured == Some(*config) {
            return Ok(());
        }
        let (cpsr, scr) = divisors(self.clock, config.frequency).ok_or(SpiError::Unsupported)?;
        let (polarity, phase) = config.mode.bits();
        let mut cr0 = CR0_FRAME_8_BITS | scr << CR0_SCR_SHIFT;
        if polarity {
            cr0 |= CR0_SPO;
        }
        if phase {
            cr0 |= CR0_SPH;
        }
        // The manual only lets these change with the port off.
        self.regs.write(CR1, 0);
        self.regs.write(CR0, cr0);
        self.regs.write(CPSR, cpsr);
        self.regs
            .write(CR1, CR1_SSE | if config.loopback { CR1_LBM } else { 0 });
        self.configured = Some(*config);
        Ok(())
    }

    /// Throws away anything left from before, which isn't anyone's answer now.
    fn drain(&mut self) -> Result<(), SpiError> {
        for _ in 0..POLLS {
            let status = self.regs.read(SR);
            if status & SR_RNE != 0 {
                self.regs.read(DR);
            } else if status & SR_BSY == 0 {
                return Ok(());
            }
        }
        Err(SpiError::Timeout)
    }

    /// Moves `count` frames, with never more than a FIFO's worth on their way.
    fn exchange(
        &mut self,
        count: usize,
        out: impl Fn(usize) -> u8,
        mut input: impl FnMut(usize, u8),
    ) -> Result<(), SpiError> {
        let (mut sent, mut received) = (0, 0);
        let mut polls = 0;
        while received < count {
            let status = self.regs.read(SR);
            let mut moved = false;
            if sent < count && sent - received < FIFO_DEPTH && status & SR_TNF != 0 {
                self.regs.write(DR, u32::from(out(sent)));
                sent += 1;
                moved = true;
            }
            if status & SR_RNE != 0 {
                input(received, self.regs.read(DR) as u8);
                received += 1;
                moved = true;
            }
            polls = if moved { 0 } else { polls + 1 };
            if polls > POLLS {
                return Err(SpiError::Timeout);
            }
        }
        Ok(())
    }

    fn with_chip_selected(
        &mut self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        body: impl FnOnce(&mut Self) -> Result<(), SpiError>,
    ) -> Result<(), SpiError> {
        self.apply(config)?;
        self.drain()?;
        if let Some(cs) = cs {
            cs.set_active(true)?;
        }
        let result = body(self);
        // Even if it failed: a chip left selected takes whatever comes next as more of this.
        let released = cs.map_or(Ok(()), |cs| cs.set_active(false));
        result.and(released)
    }

    pub fn transfer(
        &mut self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        command: &[u8],
        out: &[u8],
        input: &mut [u8],
    ) -> Result<(), SpiError> {
        self.with_chip_selected(config, cs, |port| {
            port.exchange(command.len(), |at| command[at], |_, _| {})?;
            port.exchange(out.len(), |at| out[at], |_, _| {})?;
            port.exchange(input.len(), |_| 0, |at, byte| input[at] = byte)
        })
    }

    pub fn transceive(
        &mut self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), SpiError> {
        let count = tx.len().max(rx.len());
        self.with_chip_selected(config, cs, |port| {
            port.exchange(
                count,
                |at| tx.get(at).copied().unwrap_or(0),
                |at, byte| {
                    if let Some(slot) = rx.get_mut(at) {
                        *slot = byte;
                    }
                },
            )
        })
    }

    /// Turns the port off and on, which is all there is to suspending it.
    pub fn set_suspended(&mut self, suspended: bool) {
        self.suspended = suspended;
        // Coming back goes through `apply`, which needs to do it all again.
        self.configured = None;
        if suspended {
            self.regs.write(CR1, 0);
        }
    }

    #[cfg(test)]
    fn regs(&mut self) -> &mut R {
        &mut self.regs
    }
}

impl<R: Regs> Pl022<R> {
    /// Sets it up for a transaction moved by [`pump`] from its interrupt, with anything left from
    /// before thrown away. The chip select is the caller's.
    pub fn begin(&mut self, config: &SpiConfig) -> Result<(), SpiError> {
        self.apply(config)?;
        self.drain()
    }
}

/// How far a transaction moved by the interrupt has got: `count` frames each way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Exchange {
    count: usize,
    sent: usize,
    received: usize,
}

impl Exchange {
    pub const fn new(count: usize) -> Self {
        Self {
            count,
            sent: 0,
            received: 0,
        }
    }

    pub fn is_done(&self) -> bool {
        self.received == self.count
    }

    pub fn received(&self) -> usize {
        self.received
    }
}

/// Receive FIFO half full, and frames left in it for a while.
const INT_RX_RT: u32 = 0b110;

/// One go at a transaction, from its interrupt, or to start it: takes what's come, and keeps up to a
/// FIFO's worth on their way, as `exchange` does. Then asks for the interrupt that says there's more to
/// do: room to send while there's something to, and otherwise frames arriving, or sitting there for a
/// while, which is the end of a transaction shorter than half a FIFO. It's all masked once it's done,
/// which is true when this returns true.
pub fn pump<R: Regs>(
    regs: &mut R,
    exchange: &mut Exchange,
    out: impl Fn(usize) -> u8,
    mut input: impl FnMut(usize, u8),
) -> bool {
    loop {
        let mut moved = false;
        while exchange.received < exchange.count && regs.read(SR) & SR_RNE != 0 {
            input(exchange.received, regs.read(DR) as u8);
            exchange.received += 1;
            moved = true;
        }
        while exchange.sent < exchange.count
            && exchange.sent - exchange.received < FIFO_DEPTH
            && regs.read(SR) & SR_TNF != 0
        {
            regs.write(DR, u32::from(out(exchange.sent)));
            exchange.sent += 1;
            moved = true;
        }
        // Once a FIFO's worth is out, it's for the interrupt to say when to look again.
        if !moved || exchange.sent - exchange.received == FIFO_DEPTH || exchange.is_done() {
            break;
        }
    }
    regs.write(ICR, INT_RTIC_RORIC);
    let wanted = if exchange.is_done() {
        0
    } else if exchange.sent < exchange.count {
        INT_TX | INT_RX_RT
    } else {
        INT_RX_RT
    };
    regs.write(IMSC, wanted);
    exchange.is_done()
}

// These two only touch the interrupt registers, so they don't get in the way of a transaction under
// way, which is why a handler can call them with whatever has the rest of the port.

/// Whether this port's interrupting, which touches nothing.
pub fn pending<R: Regs>(regs: &mut R) -> bool {
    regs.read(MIS) != 0
}

/// Asks for one interrupt, as soon as the transmit FIFO is half empty.
pub fn arm_interrupt<R: Regs>(regs: &mut R) {
    regs.write(IMSC, INT_TX);
}

/// True if it was this port interrupting, in which case that's over. It's for a line that may have
/// others on it, so nothing is touched otherwise.
pub fn take_interrupt<R: Regs>(regs: &mut R) -> bool {
    if regs.read(MIS) == 0 {
        return false;
    }
    regs.write(IMSC, 0);
    regs.write(ICR, INT_RTIC_RORIC);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use core::cell::Cell;
    use std::collections::VecDeque;
    use std::vec;
    use std::vec::Vec;

    /// A PL022 in front of a peripheral that answers each byte with its inverse. Unlike a real line it
    /// takes one poll to send a frame, which is what catches a driver overfilling the FIFOs.
    #[derive(Default)]
    struct Model {
        /// How many register accesses a frame takes to go, for how slow the line is next to the CPU.
        pace: u32,
        accesses: u32,
        most_on_their_way: usize,
        cr0: u32,
        cr1: u32,
        cpsr: u32,
        imsc: u32,
        tx: VecDeque<u8>,
        rx: VecDeque<u8>,
        overruns: u32,
        written_while_on: u32,
        sent: Vec<u8>,
    }

    impl Model {
        fn step(&mut self) {
            // Only this many frames on their way can never overrun, however long the CPU's away for.
            self.most_on_their_way = self.most_on_their_way.max(self.tx.len() + self.rx.len());
            self.accesses += 1;
            if self.accesses < self.pace {
                return;
            }
            self.accesses = 0;
            if self.cr1 & CR1_SSE != 0
                && let Some(byte) = self.tx.pop_front()
            {
                self.sent.push(byte);
                if self.rx.len() == FIFO_DEPTH {
                    self.overruns += 1;
                } else {
                    self.rx.push_back(if self.cr1 & CR1_LBM != 0 { byte } else { !byte });
                }
            }
        }
    }

    impl Regs for &mut Model {
        fn read(&mut self, offset: usize) -> u32 {
            self.step();
            match offset {
                CR0 => self.cr0,
                CR1 => self.cr1,
                CPSR => self.cpsr,
                IMSC => self.imsc,
                DR => u32::from(self.rx.pop_front().unwrap_or(0)),
                SR => {
                    let mut status = 0;
                    if self.tx.len() < FIFO_DEPTH {
                        status |= SR_TNF;
                    }
                    if !self.rx.is_empty() {
                        status |= SR_RNE;
                    }
                    if !self.tx.is_empty() {
                        status |= SR_BSY;
                    }
                    status
                }
                MIS => {
                    let mut raw = 0;
                    if self.tx.len() <= FIFO_DEPTH / 2 {
                        raw |= INT_TX;
                    }
                    if self.rx.len() >= FIFO_DEPTH / 2 {
                        raw |= 1 << 2;
                    }
                    // Frames left with nothing else coming, which a real one says after a while.
                    if !self.rx.is_empty() && self.tx.is_empty() {
                        raw |= 1 << 1;
                    }
                    self.imsc & raw
                }
                0xfe0 => 0x22,
                0xfe4 => 0x10,
                _ => panic!("no register at {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                CR0 => {
                    if self.cr1 & CR1_SSE != 0 {
                        self.written_while_on += 1;
                    }
                    self.cr0 = value;
                }
                CR1 => self.cr1 = value,
                CPSR => {
                    if self.cr1 & CR1_SSE != 0 {
                        self.written_while_on += 1;
                    }
                    assert!(value & 1 == 0 && value >= 2, "the manual has it even, and at least two");
                    self.cpsr = value;
                }
                IMSC => self.imsc = value,
                ICR => {}
                DR => {
                    assert!(self.tx.len() < FIFO_DEPTH, "written to a full FIFO");
                    self.tx.push_back(value as u8);
                }
                _ => panic!("no register at {offset:#x}"),
            }
            self.step();
        }
    }

    const CLOCK: u32 = 25_000_000;

    #[test]
    fn dividers_are_the_best_the_hardware_can_do() {
        let mut rng = Rng::new(0x22);
        for _ in 0..2000 {
            let clock = rng.below(200_000_000) as u32 + 1;
            let wanted = rng.below(u64::from(clock) * 2) as u32;
            let mut best = None;
            if wanted != 0 {
                for cpsr in (2..=254u64).step_by(2) {
                    for scr in 0..=255u64 {
                        let divide = cpsr * (scr + 1);
                        if u64::from(clock) <= u64::from(wanted) * divide {
                            best = Some(best.map_or(divide, |b: u64| b.min(divide)));
                        }
                    }
                }
            }
            let found = divisors(clock, wanted).map(|(cpsr, scr)| {
                assert!(cpsr % 2 == 0 && (2..=254).contains(&cpsr) && scr <= 255);
                u64::from(cpsr) * (u64::from(scr) + 1)
            });
            assert_eq!(found, best, "{clock} wanting {wanted}");
        }
    }

    #[test]
    fn too_slow_or_zero_is_refused() {
        assert_eq!(divisors(CLOCK, 0), None);
        assert_eq!(divisors(CLOCK, 1), None);
        assert!(divisors(CLOCK, CLOCK.div_ceil(254 * 256)).is_some());
    }

    #[test]
    fn modes_and_dividers_reach_the_registers_with_the_port_off() {
        let mut model = Model::default();
        let mut port = Pl022::new(&mut model, CLOCK);
        port.init().unwrap();
        let config = SpiConfig::new(1_000_000).mode(super::super::SpiMode::Mode3);
        port.transceive(&config, None, &[1], &mut [0]).unwrap();
        port.transceive(&config.mode(super::super::SpiMode::Mode1), None, &[1], &mut [0])
            .unwrap();
        assert_eq!(model.cr0 & 0xff, CR0_FRAME_8_BITS | CR0_SPH);
        let (cpsr, scr) = (model.cpsr, model.cr0 >> CR0_SCR_SHIFT);
        // 25 MHz doesn't divide evenly to that, so the next one down.
        assert_eq!(cpsr * (1 + scr), 26);
        assert_eq!(model.written_while_on, 0);
    }

    /// What an interrupt controller would do: call `pump` whenever the line's up, and otherwise let
    /// the line go on at its pace, as time passing.
    fn by_interrupt(model: &mut Model, count: usize, tx: &[u8], rx: &mut [u8]) -> u32 {
        let mut regs = &mut *model;
        let mut exchange = Exchange::new(count);
        let mut interrupts = 0;
        let mut done = pump(&mut regs, &mut exchange, |at| tx[at], |at, byte| rx[at] = byte);
        let mut idle = 0;
        while !done {
            if regs.read(MIS) != 0 {
                interrupts += 1;
                idle = 0;
                done = pump(&mut regs, &mut exchange, |at| tx[at], |at, byte| rx[at] = byte);
            } else {
                idle += 1;
                assert!(idle < 10_000, "no interrupt came, with {:?}", exchange);
            }
        }
        assert_eq!(regs.imsc, 0, "everything's masked at the end");
        interrupts
    }

    #[test]
    fn by_interrupt_it_never_overruns_and_ends_with_everything_masked() {
        let mut rng = Rng::new(0x1022);
        for _ in 0..300 {
            let mut model = Model {
                pace: rng.below(20) as u32,
                cr1: CR1_SSE,
                ..Model::default()
            };
            let count = 1 + rng.pick(300);
            let tx: Vec<u8> = (0..count).map(|_| rng.next() as u8).collect();
            let mut rx = vec![0; count];
            let interrupts = by_interrupt(&mut model, count, &tx, &mut rx);
            let inverted: Vec<u8> = tx.iter().map(|b| !b).collect();
            assert_eq!(rx, inverted);
            assert_eq!(model.overruns, 0);
            assert!(model.most_on_their_way <= FIFO_DEPTH);
            // Each interrupt moves at most a FIFO's worth.
            assert!(
                interrupts as usize + 1 >= count.div_ceil(FIFO_DEPTH),
                "{interrupts} for {count}"
            );
        }
    }

    #[test]
    fn stale_answers_are_not_taken_for_new_ones() {
        let mut model = Model::default();
        model.rx.extend([1, 2, 3]);
        let mut port = Pl022::new(&mut model, CLOCK);
        let mut back = [0; 2];
        port.transceive(&SpiConfig::new(1_000_000), None, &[0xf0, 0x0f], &mut back)
            .unwrap();
        assert_eq!(back, [0x0f, 0xf0]);
    }

    struct Pin<'a>(&'a Cell<u32>, &'a Cell<bool>);

    impl ChipSelect for Pin<'_> {
        fn set_active(&self, active: bool) -> Result<(), SpiError> {
            assert_ne!(self.1.get(), active, "the chip select went the same way twice");
            self.1.set(active);
            self.0.set(self.0.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn a_chip_is_released_even_if_the_transaction_failed() {
        let moves = Cell::new(0);
        let active = Cell::new(false);
        let cs = Pin(&moves, &active);
        struct Stuck;
        impl Regs for Stuck {
            fn read(&mut self, offset: usize) -> u32 {
                if offset == SR { SR_TNF } else { 0 }
            }
            fn write(&mut self, _: usize, _: u32) {}
        }
        let mut port = Pl022::new(Stuck, CLOCK);
        assert_eq!(
            port.transceive(&SpiConfig::new(1_000_000), Some(&cs), &[0; 16], &mut []),
            Err(SpiError::Timeout)
        );
        assert_eq!(moves.get(), 2);
        assert!(!active.get());
    }

    #[test]
    fn suspended_it_refuses_and_is_off_and_comes_back() {
        let mut model = Model::default();
        let mut port = Pl022::new(&mut model, CLOCK);
        let config = SpiConfig::new(1_000_000);
        port.transceive(&config, None, &[1], &mut [0]).unwrap();
        port.set_suspended(true);
        assert_eq!(port.transceive(&config, None, &[1], &mut [0]), Err(SpiError::Suspended));
        assert_eq!(port.regs().cr1 & CR1_SSE, 0);
        port.set_suspended(false);
        let mut back = [0];
        port.transceive(&config, None, &[0x55], &mut back).unwrap();
        assert_eq!(back, [0xaa]);
    }

    #[test]
    fn an_interrupt_is_taken_once_and_only_if_it_was_asked_for() {
        let mut model = Model::default();
        let mut regs = &mut model;
        assert!(!take_interrupt(&mut regs));
        arm_interrupt(&mut regs);
        assert!(take_interrupt(&mut regs));
        assert!(!take_interrupt(&mut regs));
    }

    #[test]
    fn random_transactions_never_overrun_and_get_every_answer() {
        let mut rng = Rng::new(0x2202);
        let mut model = Model::default();
        for _ in 0..3000 {
            let loopback = rng.below(2) == 0;
            let config = if loopback {
                SpiConfig::new(1_000_000).loopback()
            } else {
                SpiConfig::new(1_000_000)
            };
            let tx: Vec<u8> = (0..rng.below(64)).map(|_| rng.next() as u8).collect();
            let command: Vec<u8> = (0..rng.below(6)).map(|_| rng.next() as u8).collect();
            let mut rx = vec![0; rng.below(64) as usize];
            model.sent.clear();
            model.pace = rng.below(20) as u32;
            let mut port = Pl022::new(&mut model, CLOCK);
            if rng.below(2) == 0 {
                port.transceive(&config, None, &tx, &mut rx).unwrap();
                let count = tx.len().max(rx.len());
                let expected: Vec<u8> = (0..rx.len())
                    .map(|at| {
                        let sent = tx.get(at).copied().unwrap_or(0);
                        if loopback { sent } else { !sent }
                    })
                    .collect();
                assert_eq!(rx, expected);
                assert_eq!(model.sent.len(), count);
            } else {
                port.transfer(&config, None, &command, &tx, &mut rx).unwrap();
                assert!(rx.iter().all(|byte| *byte == if loopback { 0 } else { 0xff }));
                let mut expected = command.clone();
                expected.extend_from_slice(&tx);
                expected.resize(expected.len() + rx.len(), 0);
                assert_eq!(model.sent, expected);
            }
            assert_eq!(model.overruns, 0);
            assert!(
                model.most_on_their_way <= FIFO_DEPTH,
                "{} frames on their way",
                model.most_on_their_way
            );
        }
    }
}
