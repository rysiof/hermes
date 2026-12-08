//! Broadcom's BCM2835 RNG, `brcm,bcm2835-rng`, on the Raspberry Pi 1 to 3, as Zephyr's
//! `entropy_bcm2835_rng`: RNG_STATUS's top byte counts the words in its FIFO, and RNG_DATA hands them out.
//! It's started once, after a warm-up count, unless the firmware already has it running. Not the Pi 4's
//! BCM2711, whose RNG200 is another block.

use super::{EntropyError, POLLS};
use crate::regs::Regs;

pub const RNG_CTRL: usize = 0x00;
pub const RNG_STATUS: usize = 0x04;
pub const RNG_DATA: usize = 0x08;
pub const RNG_INT_MASK: usize = 0x10;

pub const RNG_CTRL_RBGEN: u32 = 1;
pub const RNG_INT_OFF: u32 = 1;
/// Words the generator throws away before the first it gives, written to RNG_STATUS before it starts.
pub const RNG_WARMUP: u32 = 0x40000;
const RNG_STATUS_WORDS_SHIFT: u32 = 24;

pub struct Bcm2835Rng<R: Regs> {
    regs: R,
}

impl<R: Regs> Bcm2835Rng<R> {
    /// Running, and with its interrupt masked, as it's polled, if `mask_interrupt`: RNG_INT_MASK is past the 16
    /// bytes devicetrees give it, Zephyr's among them, though Zephyr writes it anyway. QEMU models those 16 bytes
    /// and no interrupt, and ignores a write past them.
    pub fn new(mut regs: R, mask_interrupt: bool) -> Self {
        if mask_interrupt {
            regs.write(RNG_INT_MASK, RNG_INT_OFF);
        }
        if regs.read(RNG_CTRL) & RNG_CTRL_RBGEN == 0 {
            regs.write(RNG_STATUS, RNG_WARMUP);
            regs.write(RNG_CTRL, RNG_CTRL_RBGEN);
        }
        Self { regs }
    }

    pub fn fill(&mut self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        let mut chunks = buffer.chunks_mut(4).peekable();
        while chunks.peek().is_some() {
            let mut polls = 0;
            let mut words = self.words();
            while words == 0 {
                polls += 1;
                if polls == POLLS {
                    return Err(EntropyError::Failed);
                }
                words = self.words();
            }
            for chunk in chunks.by_ref().take(words as usize) {
                let word = self.regs.read(RNG_DATA).to_le_bytes();
                chunk.copy_from_slice(&word[..chunk.len()]);
            }
        }
        Ok(())
    }

    fn words(&mut self) -> u32 {
        self.regs.read(RNG_STATUS) >> RNG_STATUS_WORDS_SHIFT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A FIFO of four words that fills a word every few looks at RNG_STATUS once it's running and warmed up;
    /// the words count up from 1, and a read of an empty FIFO is counted, as the hardware's would be stale.
    struct Model {
        ctrl: u32,
        warmup: u32,
        int_mask: u32,
        fifo: u32,
        looks: u32,
        every: u32,
        next: u32,
        empty_reads: u32,
    }

    impl Model {
        fn new(every: u32) -> Self {
            Self {
                ctrl: 0,
                warmup: 0,
                int_mask: 0,
                fifo: 0,
                looks: 0,
                every,
                next: 1,
                empty_reads: 0,
            }
        }
    }

    impl Regs for &mut Model {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                RNG_CTRL => self.ctrl,
                RNG_STATUS => {
                    if self.ctrl & RNG_CTRL_RBGEN != 0 && self.warmup != 0 && self.every != u32::MAX {
                        self.looks += 1;
                        if self.looks >= self.every && self.fifo < 4 {
                            self.looks = 0;
                            self.fifo += 1;
                        }
                    }
                    self.fifo << 24 | self.warmup
                }
                RNG_DATA => {
                    if self.fifo == 0 {
                        self.empty_reads += 1;
                        return 0;
                    }
                    self.fifo -= 1;
                    self.next += 1;
                    self.next - 1
                }
                _ => panic!("read of {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                RNG_CTRL => self.ctrl = value,
                RNG_STATUS => self.warmup = value & 0xfffff,
                RNG_INT_MASK => self.int_mask = value,
                _ => panic!("write of {offset:#x}"),
            }
        }
    }

    #[test]
    fn it_is_started_after_a_warm_up_with_its_interrupt_masked() {
        let mut model = Model::new(1);
        Bcm2835Rng::new(&mut model, true);
        assert_eq!(
            (model.ctrl, model.warmup, model.int_mask),
            (RNG_CTRL_RBGEN, RNG_WARMUP, RNG_INT_OFF)
        );
    }

    #[test]
    fn its_interrupt_is_left_alone_where_the_register_isnt_its() {
        let mut model = Model::new(1);
        model.int_mask = 0x55;
        Bcm2835Rng::new(&mut model, false);
        assert_eq!((model.ctrl, model.int_mask), (RNG_CTRL_RBGEN, 0x55));
    }

    #[test]
    fn one_the_firmware_started_is_left_running() {
        let mut model = Model::new(1);
        model.ctrl = RNG_CTRL_RBGEN;
        model.warmup = 7;
        Bcm2835Rng::new(&mut model, true);
        assert_eq!(model.warmup, 7);
    }

    #[test]
    fn words_come_only_from_a_fifo_with_them_in() {
        let mut model = Model::new(3);
        let mut buffer = [0xa5u8; 24];
        Bcm2835Rng::new(&mut model, true).fill(&mut buffer[..22]).unwrap();
        let mut expected = [0xa5u8; 24];
        for (index, chunk) in expected[..22].chunks_mut(4).enumerate() {
            let word = (index as u32 + 1).to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
        assert_eq!(buffer, expected);
        assert_eq!(model.empty_reads, 0);
    }

    #[test]
    fn a_fifo_that_never_fills_fails() {
        let mut model = Model::new(u32::MAX);
        assert_eq!(
            Bcm2835Rng::new(&mut model, true).fill(&mut [0; 4]),
            Err(EntropyError::Failed)
        );
        assert_eq!(model.empty_reads, 0);
    }
}
