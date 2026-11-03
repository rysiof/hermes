//! An array of bits with region operations, after Zephyr's `sys_bitarray`: finding a run of clear bits
//! and setting it in one go, which is what an allocator of contiguous blocks is made of. `W` is the
//! number of 32-bit words, as a const generic can't yet be worked out from a count of bits.
//!
//! No atomics: `&mut self`, and a lock around it if it's shared. Every region is checked before anything
//! changes, so a failed call leaves the bits as they were.

/// Why a request on a bit array failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BitArrayError {
    /// A bit or a region that isn't inside the array, or an empty one.
    OutOfRange,
    /// There's no clear run that long.
    NoSpace,
    /// The region isn't all in the state it had to be in, such as freeing what's already free.
    WrongState,
}

/// `bits` bits, in `W` words.
#[derive(Clone, Copy)]
pub struct BitArray<const W: usize> {
    words: [u32; W],
    bits: usize,
}

const WORD_BITS: usize = 32;

/// The bits of one word that a region covers.
const fn word_mask(start: usize, end: usize, word: usize) -> u32 {
    let first = word * WORD_BITS;
    let low = start.saturating_sub(first);
    let high = if end < first + WORD_BITS {
        end - first
    } else {
        WORD_BITS
    };
    if low >= high {
        return 0;
    }
    let width = high - low;
    (if width == WORD_BITS { u32::MAX } else { (1 << width) - 1 }) << low
}

impl<const W: usize> BitArray<W> {
    /// All clear. `bits` has to fit in `W` words.
    pub const fn new(bits: usize) -> Self {
        assert!(bits <= W * WORD_BITS, "more bits than the words hold");
        Self { words: [0; W], bits }
    }

    pub const fn bits(&self) -> usize {
        self.bits
    }

    fn check(&self, start: usize, count: usize) -> Result<usize, BitArrayError> {
        let end = start.checked_add(count).ok_or(BitArrayError::OutOfRange)?;
        if count == 0 || end > self.bits {
            return Err(BitArrayError::OutOfRange);
        }
        Ok(end)
    }

    pub fn test(&self, bit: usize) -> Result<bool, BitArrayError> {
        self.check(bit, 1)?;
        Ok(self.words[bit / WORD_BITS] & (1 << (bit % WORD_BITS)) != 0)
    }

    pub fn set(&mut self, bit: usize) -> Result<(), BitArrayError> {
        self.check(bit, 1)?;
        self.words[bit / WORD_BITS] |= 1 << (bit % WORD_BITS);
        Ok(())
    }

    pub fn clear(&mut self, bit: usize) -> Result<(), BitArrayError> {
        self.check(bit, 1)?;
        self.words[bit / WORD_BITS] &= !(1 << (bit % WORD_BITS));
        Ok(())
    }

    /// Sets a bit, and says what it was.
    pub fn test_and_set(&mut self, bit: usize) -> Result<bool, BitArrayError> {
        let was = self.test(bit)?;
        self.set(bit)?;
        Ok(was)
    }

    /// Clears a bit, and says what it was.
    pub fn test_and_clear(&mut self, bit: usize) -> Result<bool, BitArrayError> {
        let was = self.test(bit)?;
        self.clear(bit)?;
        Ok(was)
    }

    fn words_of(start: usize, end: usize) -> core::ops::Range<usize> {
        start / WORD_BITS..(end - 1) / WORD_BITS + 1
    }

    /// True if every bit of the region is set.
    pub fn is_region_set(&self, start: usize, count: usize) -> Result<bool, BitArrayError> {
        let end = self.check(start, count)?;
        Ok(Self::words_of(start, end).all(|w| {
            let mask = word_mask(start, end, w);
            self.words[w] & mask == mask
        }))
    }

    /// True if every bit of the region is clear.
    pub fn is_region_clear(&self, start: usize, count: usize) -> Result<bool, BitArrayError> {
        let end = self.check(start, count)?;
        Ok(Self::words_of(start, end).all(|w| self.words[w] & word_mask(start, end, w) == 0))
    }

    /// Sets a region whatever it holds now.
    pub fn set_region(&mut self, start: usize, count: usize) -> Result<(), BitArrayError> {
        let end = self.check(start, count)?;
        for w in Self::words_of(start, end) {
            self.words[w] |= word_mask(start, end, w);
        }
        Ok(())
    }

    /// Clears a region whatever it holds now.
    pub fn clear_region(&mut self, start: usize, count: usize) -> Result<(), BitArrayError> {
        let end = self.check(start, count)?;
        for w in Self::words_of(start, end) {
            self.words[w] &= !word_mask(start, end, w);
        }
        Ok(())
    }

    /// Sets a region that has to be clear now.
    pub fn test_and_set_region(&mut self, start: usize, count: usize) -> Result<(), BitArrayError> {
        if !self.is_region_clear(start, count)? {
            return Err(BitArrayError::WrongState);
        }
        self.set_region(start, count)
    }

    /// Clears a region that has to be set now, which is `sys_bitarray_free`.
    pub fn free(&mut self, start: usize, count: usize) -> Result<(), BitArrayError> {
        if !self.is_region_set(start, count)? {
            return Err(BitArrayError::WrongState);
        }
        self.clear_region(start, count)
    }

    /// The next clear bit from `from`, in a word at a time.
    fn next_clear(&self, from: usize) -> Option<usize> {
        let mut bit = from;
        while bit < self.bits {
            let inverted = !self.words[bit / WORD_BITS] >> (bit % WORD_BITS);
            if inverted != 0 {
                let found = bit + inverted.trailing_zeros() as usize;
                return (found < self.bits).then_some(found);
            }
            bit = (bit / WORD_BITS + 1) * WORD_BITS;
        }
        None
    }

    /// Finds the first clear run of `count` bits, lowest first, and sets it. Says where it is.
    pub fn alloc(&mut self, count: usize) -> Result<usize, BitArrayError> {
        if count == 0 || count > self.bits {
            return Err(if count == 0 {
                BitArrayError::OutOfRange
            } else {
                BitArrayError::NoSpace
            });
        }
        let mut start = 0;
        while let Some(found) = self.next_clear(start) {
            if found + count > self.bits {
                break;
            }
            match (found..found + count).find(|&b| self.words[b / WORD_BITS] & (1 << (b % WORD_BITS)) != 0) {
                None => {
                    self.set_region(found, count)?;
                    return Ok(found);
                }
                Some(blocker) => start = blocker + 1,
            }
        }
        Err(BitArrayError::NoSpace)
    }

    /// How many bits are set.
    pub fn popcount(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// How many bits of a region are set.
    pub fn popcount_region(&self, start: usize, count: usize) -> Result<usize, BitArrayError> {
        let end = self.check(start, count)?;
        Ok(Self::words_of(start, end)
            .map(|w| (self.words[w] & word_mask(start, end, w)).count_ones() as usize)
            .sum())
    }

    /// Flips the bits of a region that are set in `other`.
    pub fn xor(&mut self, other: &Self, start: usize, count: usize) -> Result<(), BitArrayError> {
        if other.bits != self.bits {
            return Err(BitArrayError::OutOfRange);
        }
        let end = self.check(start, count)?;
        for w in Self::words_of(start, end) {
            self.words[w] ^= other.words[w] & word_mask(start, end, w);
        }
        Ok(())
    }

    /// The lowest set bit of the whole array, and clears it.
    pub fn take_first_set(&mut self) -> Option<usize> {
        for (index, word) in self.words.iter_mut().enumerate() {
            if *word != 0 {
                let bit = word.trailing_zeros() as usize;
                *word &= *word - 1;
                return Some(index * WORD_BITS + bit);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn a_region_crossing_words_is_set_and_cleared_exactly() {
        let mut a = BitArray::<3>::new(96);
        a.set_region(30, 40).unwrap();
        for bit in 0..96 {
            assert_eq!(a.test(bit).unwrap(), (30..70).contains(&bit), "bit {bit}");
        }
        assert_eq!(a.popcount(), 40);
        assert_eq!(a.popcount_region(28, 4).unwrap(), 2);
        a.clear_region(31, 38).unwrap();
        assert_eq!(a.popcount(), 2);
        assert!(a.test(30).unwrap() && a.test(69).unwrap());
    }

    #[test]
    fn nothing_outside_the_array_is_allowed() {
        let mut a = BitArray::<2>::new(40);
        assert_eq!(a.test(40), Err(BitArrayError::OutOfRange));
        assert_eq!(a.set(40), Err(BitArrayError::OutOfRange));
        assert_eq!(a.set_region(30, 11), Err(BitArrayError::OutOfRange));
        assert_eq!(a.set_region(0, 0), Err(BitArrayError::OutOfRange));
        assert_eq!(a.set_region(usize::MAX, 2), Err(BitArrayError::OutOfRange));
        assert_eq!(a.alloc(0), Err(BitArrayError::OutOfRange));
        assert_eq!(a.alloc(41), Err(BitArrayError::NoSpace));
        // The last few bits of the last word exist in memory but not in the array.
        a.set_region(0, 40).unwrap();
        assert_eq!(a.alloc(1), Err(BitArrayError::NoSpace));
        assert_eq!(a.popcount(), 40);
    }

    #[test]
    fn freeing_what_is_not_allocated_changes_nothing() {
        let mut a = BitArray::<1>::new(32);
        a.set_region(0, 4).unwrap();
        assert_eq!(a.free(2, 4), Err(BitArrayError::WrongState));
        assert_eq!(a.popcount(), 4);
        assert_eq!(a.test_and_set_region(3, 2), Err(BitArrayError::WrongState));
        assert_eq!(a.popcount(), 4);
        a.free(0, 4).unwrap();
        assert_eq!(a.popcount(), 0);
    }

    #[test]
    fn the_whole_of_a_word_exact_array_can_be_allocated() {
        let mut a = BitArray::<2>::new(64);
        assert_eq!(a.alloc(64), Ok(0));
        assert_eq!(a.popcount(), 64);
        a.free(0, 64).unwrap();
        assert_eq!(a.alloc(33), Ok(0));
        assert_eq!(a.alloc(31), Ok(33));
        assert_eq!(a.alloc(1), Err(BitArrayError::NoSpace));
    }

    #[test]
    fn test_and_operations_report_the_old_value() {
        let mut a = BitArray::<1>::new(8);
        assert_eq!(a.test_and_set(3), Ok(false));
        assert_eq!(a.test_and_set(3), Ok(true));
        assert_eq!(a.test_and_clear(3), Ok(true));
        assert_eq!(a.test_and_clear(3), Ok(false));
    }

    #[test]
    fn xor_only_touches_its_region() {
        let mut a = BitArray::<2>::new(64);
        let mut b = BitArray::<2>::new(64);
        b.set_region(0, 64).unwrap();
        a.xor(&b, 28, 8).unwrap();
        assert_eq!(a.popcount(), 8);
        assert!(a.is_region_set(28, 8).unwrap());
        a.xor(&b, 30, 2).unwrap();
        assert_eq!(a.popcount(), 6);
    }

    #[test]
    fn take_first_set_goes_in_order() {
        let mut a = BitArray::<2>::new(64);
        for bit in [40, 3, 33] {
            a.set(bit).unwrap();
        }
        assert_eq!(a.take_first_set(), Some(3));
        assert_eq!(a.take_first_set(), Some(33));
        assert_eq!(a.take_first_set(), Some(40));
        assert_eq!(a.take_first_set(), None);
    }

    #[test]
    fn agrees_with_a_vector_of_bools_under_random_operations() {
        const BITS: usize = 150;
        let mut rng = Rng::new(0xb17a);
        let mut a = BitArray::<5>::new(BITS);
        let mut model = [false; BITS];
        let mut live: Vec<(usize, usize)> = Vec::new();
        for _ in 0..100_000 {
            match rng.pick(6) {
                0 | 1 => {
                    let count = rng.pick(20) + 1;
                    // The lowest run long enough, as `alloc` promises.
                    let expected = (0..=BITS - count).find(|&s| model[s..s + count].iter().all(|b| !b));
                    match (a.alloc(count), expected) {
                        (Ok(start), Some(want)) => {
                            assert_eq!(start, want);
                            model[start..start + count].fill(true);
                            live.push((start, count));
                        }
                        (Err(BitArrayError::NoSpace), None) => {}
                        (got, want) => panic!("alloc({count}): {got:?}, the model says {want:?}"),
                    }
                }
                2 if !live.is_empty() => {
                    let (start, count) = live.swap_remove(rng.pick(live.len()));
                    a.free(start, count).unwrap();
                    model[start..start + count].fill(false);
                }
                _ => {
                    let start = rng.pick(BITS);
                    let count = rng.pick(BITS - start) + 1;
                    let range = &model[start..start + count];
                    assert_eq!(a.is_region_set(start, count).unwrap(), range.iter().all(|b| *b));
                    assert_eq!(a.is_region_clear(start, count).unwrap(), range.iter().all(|b| !b));
                    assert_eq!(
                        a.popcount_region(start, count).unwrap(),
                        range.iter().filter(|b| **b).count()
                    );
                }
            }
            assert_eq!(a.popcount(), model.iter().filter(|b| **b).count());
        }
    }
}
