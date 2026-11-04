//! Flash that keeps to all of real flash's rules, and can lose power in the middle of any write or
//! erase, in each of the ways [`Cut`] says. What's on it afterwards is what a real chip might hold.
//! For the tests of what has to survive that: NVS, ZMS and littlefs.

use super::{Flash, FlashGeometry, StorageError};
use std::vec;
use std::vec::Vec;

/// How an operation is interrupted, in order of how much of it gets done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cut {
    /// None of it happened.
    Nothing,
    /// The first half of it did.
    Half,
    /// All but the end of it did, and the end got random bits of it.
    Torn,
    /// All of it did, and the power went straight after.
    Everything,
}

pub(crate) const CUTS: [Cut; 4] = [Cut::Nothing, Cut::Half, Cut::Torn, Cut::Everything];

/// Flash that keeps to all of real flash's rules, and can lose power.
///
/// It's stricter than the rules: no piece may be programmed twice between erases, which is what's
/// promised in the store's documentation, and also what some real flash needs.
#[derive(Clone)]
pub(crate) struct PowerFlash {
    pub(crate) memory: Vec<u8>,
    pub(crate) erase_size: usize,
    pub(crate) write_size: usize,
    /// How many more writes and erases go through before the one that's cut.
    pub(crate) budget: Option<usize>,
    pub(crate) cut: Cut,
    pub(crate) rng: u64,
    pub(crate) dead: bool,
    pub(crate) operations: usize,
    pub(crate) writes: usize,
    pub(crate) erases: usize,
    pub(crate) erase_counts: Vec<usize>,
}

impl PowerFlash {
    pub(crate) fn new(sectors: usize, erase_size: usize, write_size: usize) -> Self {
        Self {
            memory: vec![0xff; sectors * erase_size],
            erase_size,
            write_size,
            budget: None,
            cut: Cut::Nothing,
            rng: 1,
            dead: false,
            operations: 0,
            writes: 0,
            erases: 0,
            erase_counts: vec![0; sectors],
        }
    }

    pub(crate) fn arm(&mut self, budget: usize, cut: Cut, seed: u64) {
        self.budget = Some(budget);
        self.cut = cut;
        self.rng = seed | 1;
        self.dead = false;
    }

    /// The power comes back, with no more to go.
    pub(crate) fn restore(&mut self) {
        self.budget = None;
        self.dead = false;
    }

    fn random(&mut self) -> u8 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng as u8
    }

    /// Whether this operation is the one to be cut.
    fn cut_now(&mut self) -> bool {
        self.operations += 1;
        match &mut self.budget {
            Some(0) => {
                self.budget = None;
                self.dead = true;
                true
            }
            Some(budget) => {
                *budget -= 1;
                false
            }
            None => false,
        }
    }
}

impl Flash for PowerFlash {
    fn geometry(&self) -> FlashGeometry {
        FlashGeometry {
            size: self.memory.len(),
            erase_size: self.erase_size,
            write_size: self.write_size,
        }
    }

    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        if self.dead {
            return Err(StorageError::Device);
        }
        crate::storage::check_range(offset, buffer.len(), self.memory.len())?;
        buffer.copy_from_slice(&self.memory[offset..offset + buffer.len()]);
        Ok(())
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        if self.dead {
            return Err(StorageError::Device);
        }
        crate::storage::check_range(offset, data.len(), self.memory.len())?;
        assert!(
            offset.is_multiple_of(self.write_size),
            "a write out of line at {}",
            offset
        );
        assert!(
            data.len().is_multiple_of(self.write_size),
            "a write of {} bytes",
            data.len()
        );
        let units = data.len() / self.write_size;
        for unit in 0..units {
            let at = offset + unit * self.write_size;
            assert!(
                self.memory[at..at + self.write_size].iter().all(|byte| *byte == 0xff),
                "programmed twice at {}, which isn't what was promised",
                at
            );
        }
        self.writes += 1;
        if self.cut_now() {
            let (whole, torn) = match self.cut {
                Cut::Nothing => (0, 0),
                Cut::Half => (units / 2, 0),
                Cut::Torn => (units - 1, 1),
                Cut::Everything => (units, 0),
            };
            self.memory[offset..offset + whole * self.write_size].copy_from_slice(&data[..whole * self.write_size]);
            for unit in whole..whole + torn {
                let start = unit * self.write_size;
                for (index, byte) in data[start..start + self.write_size].iter().enumerate() {
                    // Only some of the bits that were going to change have changed.
                    let noise = self.random();
                    self.memory[offset + start + index] &= byte | noise;
                }
            }
            return Err(StorageError::Device);
        }
        self.memory[offset..offset + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        if self.dead {
            return Err(StorageError::Device);
        }
        crate::storage::check_range(offset, length, self.memory.len())?;
        assert!(offset.is_multiple_of(self.erase_size));
        assert!(length.is_multiple_of(self.erase_size));
        self.erases += 1;
        self.erase_counts[offset / self.erase_size] += 1;
        if self.cut_now() {
            match self.cut {
                Cut::Nothing => {}
                Cut::Half => self.memory[offset..offset + length / 2].fill(0xff),
                Cut::Torn => {
                    // Bits come up at their own pace.
                    for index in offset..offset + length {
                        let noise = self.random();
                        self.memory[index] |= noise;
                    }
                }
                Cut::Everything => self.memory[offset..offset + length].fill(0xff),
            }
            return Err(StorageError::Device);
        }
        self.memory[offset..offset + length].fill(0xff);
        Ok(())
    }
}
