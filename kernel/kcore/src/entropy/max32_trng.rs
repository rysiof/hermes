//! Analog Devices' MAX32 TRNG, `adi,max32-trng`, as Zephyr's `entropy_max32` through the MSDK's
//! `MXC_TRNG_Random`: a word at a time in DATA, once STATUS says it's ready. Its interrupt and the AES key
//! generation that CTRL also starts aren't used.

use super::{EntropyError, POLLS};
use crate::regs::Regs;

pub const CTRL: usize = 0x0;
pub const STATUS: usize = 0x4;
pub const DATA: usize = 0x8;

/// STATUS's RDY: a word is in DATA.
pub const STATUS_RDY: u32 = 1;

pub struct Max32Trng<R: Regs> {
    regs: R,
}

impl<R: Regs> Max32Trng<R> {
    /// With its interrupt, and anything else CTRL started, off.
    pub fn new(mut regs: R) -> Self {
        regs.write(CTRL, 0);
        Self { regs }
    }

    pub fn fill(&mut self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        for chunk in buffer.chunks_mut(4) {
            let mut polls = 0;
            while self.regs.read(STATUS) & STATUS_RDY == 0 {
                polls += 1;
                if polls == POLLS {
                    return Err(EntropyError::Failed);
                }
            }
            let word = self.regs.read(DATA).to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ready every few looks, once a word's been taken; the words count up from 1.
    struct Model {
        ctrl: u32,
        ready: bool,
        looks: u32,
        every: u32,
        next: u32,
        stale_reads: u32,
    }

    impl Model {
        fn new(every: u32) -> Self {
            Self {
                ctrl: 0x2,
                ready: false,
                looks: 0,
                every,
                next: 1,
                stale_reads: 0,
            }
        }
    }

    impl Regs for &mut Model {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                STATUS => {
                    if !self.ready && self.every != u32::MAX {
                        self.looks += 1;
                        self.ready = self.looks >= self.every;
                    }
                    u32::from(self.ready)
                }
                DATA => {
                    if !self.ready {
                        self.stale_reads += 1;
                        return 0;
                    }
                    self.ready = false;
                    self.looks = 0;
                    self.next += 1;
                    0x0101_0101 * (self.next - 1)
                }
                _ => panic!("read of {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                CTRL => self.ctrl = value,
                _ => panic!("write of {offset:#x}"),
            }
        }
    }

    #[test]
    fn its_interrupt_is_off() {
        let mut model = Model::new(2);
        Max32Trng::new(&mut model);
        assert_eq!(model.ctrl, 0);
    }

    #[test]
    fn a_word_is_taken_only_when_ready_and_only_as_much_as_asked() {
        let mut model = Model::new(3);
        let mut buffer = [0xa5u8; 8];
        Max32Trng::new(&mut model).fill(&mut buffer[..6]).unwrap();
        assert_eq!(buffer, [1, 1, 1, 1, 2, 2, 0xa5, 0xa5]);
        assert_eq!(model.stale_reads, 0);
    }

    #[test]
    fn one_that_is_never_ready_fails() {
        let mut model = Model::new(u32::MAX);
        assert_eq!(Max32Trng::new(&mut model).fill(&mut [0; 3]), Err(EntropyError::Failed));
        assert_eq!(model.stale_reads, 0);
    }
}
