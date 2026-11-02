//! Which blocks of a pool are in use, after Zephyr's `sys_mem_blocks`: a bitmap, so several blocks can
//! go out together, contiguous or not, and a particular block can be claimed. The memory itself is the
//! kernel's, as this crate has no unsafe code: see `hermes::mem_blocks`.
//!
//! Unlike a slab, the size of a request isn't fixed, and it takes time in proportion to the pool. Each
//! one's bounded, so a handler can use it, though a slab is the better choice if one block will do.

use crate::bitarray::{BitArray, BitArrayError};

/// Why blocks weren't given or taken back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlocksError {
    /// Not that many free, or not that many in one run.
    NoSpace,
    /// A block that isn't in the pool, or asking for none.
    Invalid,
    /// Giving back what isn't out, or claiming what is. The pool is as it was.
    WrongState,
}

impl From<BitArrayError> for BlocksError {
    fn from(error: BitArrayError) -> Self {
        match error {
            BitArrayError::NoSpace => Self::NoSpace,
            BitArrayError::OutOfRange => Self::Invalid,
            BitArrayError::WrongState => Self::WrongState,
        }
    }
}

/// How a pool is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BlocksStats {
    pub allocated: usize,
    pub free: usize,
    /// The most that have been out at once, since the last [`Blocks::reset_peak`].
    pub peak: usize,
}

/// `count` blocks, tracked in `W` words.
pub struct Blocks<const W: usize> {
    used: BitArray<W>,
    peak: usize,
}

impl<const W: usize> Blocks<W> {
    pub const fn new(count: usize) -> Self {
        Self {
            used: BitArray::new(count),
            peak: 0,
        }
    }

    pub const fn count(&self) -> usize {
        self.used.bits()
    }

    fn note_peak(&mut self) {
        self.peak = self.peak.max(self.used.popcount());
    }

    /// A run of `count` blocks, and where it starts.
    pub fn alloc_contiguous(&mut self, count: usize) -> Result<usize, BlocksError> {
        let start = self.used.alloc(count)?;
        self.note_peak();
        Ok(start)
    }

    /// One index per entry of `out`, anywhere in the pool. All of them or none, as a caller left with
    /// some of what it needs could hold them while waiting for the rest.
    pub fn alloc(&mut self, out: &mut [usize]) -> Result<(), BlocksError> {
        if out.is_empty() {
            return Err(BlocksError::Invalid);
        }
        if self.count() - self.used.popcount() < out.len() {
            return Err(BlocksError::NoSpace);
        }
        for slot in out.iter_mut() {
            // Enough are free, as just counted, so this can't fail.
            *slot = self.used.alloc(1)?;
        }
        self.note_peak();
        Ok(())
    }

    /// Claims particular blocks, all of which have to be free.
    pub fn get(&mut self, start: usize, count: usize) -> Result<(), BlocksError> {
        self.used.test_and_set_region(start, count)?;
        self.note_peak();
        Ok(())
    }

    /// True if all these blocks are free.
    pub fn is_free(&self, start: usize, count: usize) -> Result<bool, BlocksError> {
        Ok(self.used.is_region_clear(start, count)?)
    }

    pub fn free_contiguous(&mut self, start: usize, count: usize) -> Result<(), BlocksError> {
        Ok(self.used.free(start, count)?)
    }

    /// Gives back blocks from anywhere. If one wasn't out, none of them are given back.
    pub fn free(&mut self, indices: &[usize]) -> Result<(), BlocksError> {
        for (position, &index) in indices.iter().enumerate() {
            if !self.used.is_region_set(index, 1)? || indices[..position].contains(&index) {
                return Err(BlocksError::WrongState);
            }
        }
        for &index in indices {
            self.used.clear(index)?;
        }
        Ok(())
    }

    pub fn stats(&self) -> BlocksStats {
        let allocated = self.used.popcount();
        BlocksStats {
            allocated,
            free: self.count() - allocated,
            peak: self.peak,
        }
    }

    pub fn reset_peak(&mut self) {
        self.peak = self.used.popcount();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn scattered_blocks_fill_gaps_that_a_run_cannot() {
        let mut pool = Blocks::<1>::new(8);
        assert_eq!(pool.alloc_contiguous(8), Ok(0));
        pool.free(&[1, 3, 5, 7]).unwrap();
        assert_eq!(pool.alloc_contiguous(2), Err(BlocksError::NoSpace));
        let mut out = [0; 3];
        pool.alloc(&mut out).unwrap();
        assert_eq!(out, [1, 3, 5]);
        assert_eq!(pool.stats().free, 1);
    }

    #[test]
    fn a_request_for_more_than_is_free_takes_nothing() {
        let mut pool = Blocks::<1>::new(4);
        pool.get(0, 2).unwrap();
        let mut out = [9; 3];
        assert_eq!(pool.alloc(&mut out), Err(BlocksError::NoSpace));
        assert_eq!(out, [9; 3]);
        assert_eq!(pool.stats().allocated, 2);
    }

    #[test]
    fn a_bad_free_gives_nothing_back() {
        let mut pool = Blocks::<1>::new(8);
        pool.get(0, 4).unwrap();
        assert_eq!(pool.free(&[0, 5]), Err(BlocksError::WrongState));
        assert_eq!(pool.free(&[1, 1]), Err(BlocksError::WrongState));
        assert_eq!(pool.free(&[0, 8]), Err(BlocksError::Invalid));
        assert_eq!(pool.stats().allocated, 4);
        assert_eq!(pool.free_contiguous(2, 3), Err(BlocksError::WrongState));
        assert_eq!(pool.stats().allocated, 4);
        assert_eq!(pool.get(3, 2), Err(BlocksError::WrongState));
        assert_eq!(pool.stats().allocated, 4);
    }

    #[test]
    fn the_peak_is_the_most_ever_out_and_can_be_reset() {
        let mut pool = Blocks::<1>::new(8);
        pool.get(0, 6).unwrap();
        pool.free_contiguous(0, 5).unwrap();
        assert_eq!(pool.stats().peak, 6);
        pool.reset_peak();
        assert_eq!(pool.stats().peak, 1);
    }

    #[test]
    fn agrees_with_a_model_under_random_operations() {
        const COUNT: usize = 70;
        let mut rng = Rng::new(0xb10c);
        let mut pool = Blocks::<3>::new(COUNT);
        let mut model = vec![false; COUNT];
        let mut held: Vec<Vec<usize>> = Vec::new();
        let mut peak = 0;
        for _ in 0..50_000 {
            match rng.pick(3) {
                0 => {
                    let mut out = vec![0; rng.pick(6) + 1];
                    let free = model.iter().filter(|b| !**b).count();
                    match pool.alloc(&mut out) {
                        Ok(()) => {
                            for &i in &out {
                                assert!(!model[i], "block {i} given out twice");
                                model[i] = true;
                            }
                            held.push(out);
                        }
                        Err(e) => {
                            assert_eq!(e, BlocksError::NoSpace);
                            assert!(free < out.len());
                        }
                    }
                }
                1 => {
                    let count = rng.pick(5) + 1;
                    let fits = (0..=COUNT - count).any(|s| model[s..s + count].iter().all(|b| !b));
                    match pool.alloc_contiguous(count) {
                        Ok(start) => {
                            assert!(model[start..start + count].iter().all(|b| !b));
                            model[start..start + count].fill(true);
                            held.push((start..start + count).collect());
                        }
                        Err(_) => assert!(!fits),
                    }
                }
                _ if !held.is_empty() => {
                    let group = held.swap_remove(rng.pick(held.len()));
                    pool.free(&group).unwrap();
                    for i in group {
                        model[i] = false;
                    }
                }
                _ => {}
            }
            let out = model.iter().filter(|b| **b).count();
            peak = peak.max(out);
            let stats = pool.stats();
            assert_eq!((stats.allocated, stats.free, stats.peak), (out, COUNT - out, peak));
        }
    }
}
