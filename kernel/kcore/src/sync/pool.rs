//! Which blocks of a slab are free.

/// A stack of free indices, so taking and returning a block are both one step.
pub struct IndexPool<const N: usize> {
    free: [u16; N],
    top: usize,
    in_use: [bool; N],
}

impl<const N: usize> IndexPool<N> {
    pub const fn new() -> Self {
        assert!(N <= u16::MAX as usize, "too many blocks in a slab");
        let mut free = [0; N];
        let mut i = 0;
        while i < N {
            // Handed out from the top, so lowest first, which makes tests easy to read.
            free[i] = (N - 1 - i) as u16;
            i += 1;
        }
        Self {
            free,
            top: N,
            in_use: [false; N],
        }
    }

    pub const fn available(&self) -> usize {
        self.top
    }

    pub fn alloc(&mut self) -> Option<usize> {
        if self.top == 0 {
            return None;
        }
        self.top -= 1;
        let index = self.free[self.top] as usize;
        self.in_use[index] = true;
        Some(index)
    }

    /// Returns a block. A block that isn't out is a bug in the caller, and letting it through
    /// would hand the same memory to two owners later on.
    pub fn free(&mut self, index: usize) {
        assert!(self.in_use[index], "freed a block that isn't allocated");
        self.in_use[index] = false;
        self.free[self.top] = index as u16;
        self.top += 1;
    }
}

impl<const N: usize> Default for IndexPool<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::BTreeSet;

    #[test]
    fn hands_out_each_block_once() {
        let mut pool = IndexPool::<3>::new();
        assert_eq!(pool.alloc(), Some(0));
        assert_eq!(pool.alloc(), Some(1));
        assert_eq!(pool.alloc(), Some(2));
        assert_eq!(pool.alloc(), None);
        pool.free(1);
        assert_eq!(pool.alloc(), Some(1));
    }

    #[test]
    #[should_panic(expected = "isn't allocated")]
    fn a_double_free_panics() {
        let mut pool = IndexPool::<2>::new();
        let block = pool.alloc().unwrap();
        pool.free(block);
        pool.free(block);
    }

    #[test]
    fn matches_a_set_under_random_operations() {
        for seed in 0..50 {
            let mut rng = Rng::new(seed);
            let mut pool = IndexPool::<9>::new();
            let mut out = BTreeSet::new();
            for _ in 0..2000 {
                if rng.below(2) == 0 {
                    match pool.alloc() {
                        Some(index) => {
                            assert!(index < 9);
                            assert!(out.insert(index), "block {index} is already out");
                        }
                        None => assert_eq!(out.len(), 9),
                    }
                } else if let Some(index) = out.iter().copied().nth(rng.below(9) as usize) {
                    out.remove(&index);
                    pool.free(index);
                }
                assert_eq!(pool.available(), 9 - out.len());
            }
        }
    }
}
