//! SiFive's SPI controller, `sifive,spi0`, as on the FU540 and FE310, after Zephyr's `spi_sifive`: eight
//! frames of FIFO each way, a divider of its input clock, and chip selects of its own, which are held for
//! as long as a peripheral wants by CSMODE's HOLD. Polled: its watermark interrupts aren't used.
//!
//! What goes out is pushed a FIFO's worth at a time and the same number taken back before any more, as a
//! frame received with the receive FIFO full is lost. Anything left in the receive FIFO, by a transfer that
//! timed out, is thrown away first, so it isn't taken for the next one's.
//!
//! A chip select is let go by CSMODE's OFF, hardware control off, with its CSDEF bit set so that it rests
//! inactive: under AUTO a real controller asserts it for every frame, which would select a card during the
//! clocks it's to have deselected. QEMU's `sifive_spi` drives each line to CSMODE's complement, so under OFF
//! its line stays active: there the card's never deselected, which its `ssi-sd` doesn't mind, and frames
//! sent deselected are the model's to show.

use super::{SpiConfig, SpiError};
use crate::regs::Regs;

pub const SCKDIV: usize = 0x00;
pub const SCKMODE: usize = 0x04;
pub const CSID: usize = 0x10;
pub const CSDEF: usize = 0x14;
pub const CSMODE: usize = 0x18;
pub const FMT: usize = 0x40;
pub const TXDATA: usize = 0x48;
pub const RXDATA: usize = 0x4c;
pub const IE: usize = 0x70;

/// CS goes active for each frame on its own.
pub const CSMODE_AUTO: u32 = 0;
/// Hardware control off: CS rests at its CSDEF level, inactive.
pub const CSMODE_OFF: u32 = 3;
/// CS stays active from the first frame until CSMODE changes.
pub const CSMODE_HOLD: u32 = 2;
pub const TXDATA_FULL: u32 = 1 << 31;
pub const RXDATA_EMPTY: u32 = 1 << 31;
/// Eight-bit frames, one data line, most significant bit first, and what comes in kept.
const FMT_8_BITS: u32 = 8 << 16;
const SCKDIV_MASK: u32 = 0xfff;
/// Frames in each FIFO.
pub const FIFO: usize = 8;
/// How many times to look at a FIFO before giving up on it.
const POLLS: usize = 100_000;

/// The controller, with its input clock in hertz.
pub struct Sifive<R: Regs> {
    regs: R,
    clock: u32,
}

impl<R: Regs> Sifive<R> {
    pub const fn new(regs: R, clock: u32) -> Self {
        Self { regs, clock }
    }

    /// No interrupts, and every chip select let go.
    pub fn init(&mut self) {
        self.regs.write(IE, 0);
        self.regs.write(CSMODE, CSMODE_OFF);
    }

    /// The divider for a clock at or below `frequency`: SCK is the input over 2 (div + 1).
    pub fn divider(clock: u32, frequency: u32) -> Result<u32, SpiError> {
        if frequency == 0 {
            return Err(SpiError::Unsupported);
        }
        let halves = clock.div_ceil(2 * frequency).max(1);
        let divider = halves - 1;
        if divider > SCKDIV_MASK {
            return Err(SpiError::Unsupported);
        }
        Ok(divider)
    }

    pub fn configure(&mut self, config: &SpiConfig) -> Result<(), SpiError> {
        if config.loopback {
            return Err(SpiError::Unsupported);
        }
        let divider = Self::divider(self.clock, config.frequency)?;
        let (polarity, phase) = config.mode.bits();
        self.regs.write(SCKDIV, divider);
        self.regs.write(SCKMODE, u32::from(phase) | u32::from(polarity) << 1);
        self.regs.write(FMT, FMT_8_BITS);
        Ok(())
    }

    /// Holds chip select `line` active, or lets it go.
    pub fn hold_cs(&mut self, line: u8, active: bool) {
        if active {
            self.regs.write(CSID, u32::from(line));
            self.regs.write(CSMODE, CSMODE_HOLD);
        } else {
            let resting = self.regs.read(CSDEF) | 1 << line;
            self.regs.write(CSDEF, resting);
            self.regs.write(CSMODE, CSMODE_OFF);
        }
    }

    /// Sends `length` frames, each `out(index)`, and gives each frame that comes back to `input`.
    pub fn exchange(
        &mut self,
        length: usize,
        mut out: impl FnMut(usize) -> u8,
        mut input: impl FnMut(usize, u8),
    ) -> Result<(), SpiError> {
        // A FIFO's worth at most can be left, and one more look finds it empty.
        for _ in 0..=FIFO {
            if self.regs.read(RXDATA) & RXDATA_EMPTY != 0 {
                break;
            }
        }
        let mut at = 0;
        while at < length {
            let count = (length - at).min(FIFO);
            for index in at..at + count {
                self.wait(TXDATA, TXDATA_FULL)?;
                self.regs.write(TXDATA, u32::from(out(index)));
            }
            for index in at..at + count {
                let word = self.wait(RXDATA, RXDATA_EMPTY)?;
                input(index, word as u8);
            }
            at += count;
        }
        Ok(())
    }

    /// Reads a register until `busy` is clear in it, and returns what it read then.
    fn wait(&mut self, register: usize, busy: u32) -> Result<u32, SpiError> {
        for _ in 0..POLLS {
            let word = self.regs.read(register);
            if word & busy == 0 {
                return Ok(word);
            }
        }
        Err(SpiError::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spi::SpiMode;
    use std::collections::VecDeque;
    use std::vec;
    use std::vec::Vec;

    /// The controller as QEMU's `sifive_spi` and the FU540's manual have it: a frame is moved as soon as it's
    /// written, one that comes back with the receive FIFO full is lost, and so is one written while the
    /// transmit FIFO says it's full, which it does now and then, as a slower one would. Its peripheral answers each
    /// byte with that byte plus one, and keeps what CS was for each.
    #[derive(Default)]
    struct Model {
        registers: [u32; 0x20],
        tx_waits: usize,
        /// Whether TXDATA last said it was full, until it's next looked at.
        tx_full: bool,
        rx: VecDeque<u8>,
        lost: usize,
        /// Each frame, and whether CS was active for it.
        frames: Vec<(u8, bool)>,
    }

    impl Regs for Model {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                TXDATA => {
                    self.tx_waits += 1;
                    self.tx_full = self.tx_waits.is_multiple_of(3);
                    if self.tx_full { TXDATA_FULL } else { 0 }
                }
                RXDATA => self.rx.pop_front().map_or(RXDATA_EMPTY, u32::from),
                _ => self.registers[offset / 4],
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                TXDATA => {
                    // AUTO asserts it for each frame; OFF leaves it at CSDEF, inactive.
                    let mode = self.registers[CSMODE / 4];
                    let active = mode == CSMODE_HOLD || mode == CSMODE_AUTO;
                    if self.tx_full {
                        self.lost += 1;
                        return;
                    }
                    self.frames.push((value as u8, active));
                    if self.rx.len() == FIFO {
                        self.lost += 1;
                    } else {
                        self.rx.push_back((value as u8).wrapping_add(1));
                    }
                }
                _ => self.registers[offset / 4] = value,
            }
        }
    }

    #[test]
    fn every_frame_comes_back_however_many_there_are() {
        let mut spi = Sifive::new(Model::default(), 500_000_000);
        spi.init();
        spi.configure(&SpiConfig::new(20_000_000)).unwrap();
        for length in [1, 7, 8, 9, 16, 17, 600] {
            let out: Vec<u8> = (0..length).map(|i| i as u8).collect();
            let mut back = vec![0; length];
            spi.exchange(length, |i| out[i], |i, byte| back[i] = byte).unwrap();
            let expected: Vec<u8> = out.iter().map(|b| b.wrapping_add(1)).collect();
            assert_eq!(back, expected, "{length} frames");
        }
        assert_eq!(spi.regs.lost, 0);
    }

    #[test]
    fn what_a_transfer_that_timed_out_left_isnt_taken_for_the_next() {
        let mut spi = Sifive::new(Model::default(), 500_000_000);
        spi.init();
        // Replies to frames whose transfer gave up before taking them.
        spi.regs.rx.extend([0xee, 0xdd, 0xcc]);
        let mut back = [0; 4];
        spi.exchange(4, |i| i as u8 * 2, |i, byte| back[i] = byte).unwrap();
        assert_eq!(back, [1, 3, 5, 7]);
    }

    #[test]
    fn chip_select_is_held_and_let_go() {
        let mut spi = Sifive::new(Model::default(), 500_000_000);
        spi.init();
        spi.exchange(1, |_| 1, |_, _| {}).unwrap();
        spi.hold_cs(1, true);
        spi.exchange(2, |_| 2, |_, _| {}).unwrap();
        assert_eq!(spi.regs.registers[CSID / 4], 1);
        spi.hold_cs(1, false);
        spi.exchange(1, |_| 3, |_, _| {}).unwrap();
        assert_eq!(spi.regs.frames, [(1, false), (2, true), (2, true), (3, false)]);
        assert_eq!(
            spi.regs.registers[CSDEF / 4] & 1 << 1,
            1 << 1,
            "its CSDEF bit has it rest inactive"
        );
    }

    #[test]
    fn the_clock_is_at_or_below_what_was_asked_for() {
        // 500 MHz over 2 (div + 1).
        assert_eq!(Sifive::<Model>::divider(500_000_000, 250_000_000), Ok(0));
        assert_eq!(Sifive::<Model>::divider(500_000_000, 20_000_000), Ok(12));
        assert_eq!(Sifive::<Model>::divider(500_000_000, 400_000), Ok(624));
        assert_eq!(Sifive::<Model>::divider(500_000_000, 1_000_000_000), Ok(0));
        assert_eq!(
            Sifive::<Model>::divider(500_000_000, 50_000),
            Err(SpiError::Unsupported)
        );
        assert_eq!(Sifive::<Model>::divider(500_000_000, 0), Err(SpiError::Unsupported));
        for frequency in [400_000, 1_000_000, 20_000_000, 33_000_000] {
            let divider = Sifive::<Model>::divider(500_000_000, frequency).unwrap();
            assert!(500_000_000 / (2 * (divider + 1)) <= frequency);
        }
        let mut spi = Sifive::new(Model::default(), 500_000_000);
        spi.configure(&SpiConfig::new(1_000_000).mode(SpiMode::Mode3)).unwrap();
        assert_eq!(spi.regs.registers[SCKMODE / 4], 0b11);
        assert_eq!(spi.regs.registers[FMT / 4], 8 << 16);
        assert_eq!(
            spi.configure(&SpiConfig::new(1_000_000).loopback()),
            Err(SpiError::Unsupported)
        );
    }

    #[test]
    fn a_controller_that_never_answers_times_out() {
        struct Stuck;
        impl Regs for Stuck {
            fn read(&mut self, offset: usize) -> u32 {
                if offset == RXDATA { RXDATA_EMPTY } else { 0 }
            }
            fn write(&mut self, _: usize, _: u32) {}
        }
        let mut spi = Sifive::new(Stuck, 500_000_000);
        assert_eq!(spi.exchange(1, |_| 0, |_, _| {}), Err(SpiError::Timeout));
    }
}
