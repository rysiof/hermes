//! Small helpers for randomized tests. A seeded generator keeps failures replayable
//! and this crate free of dependencies.

/// xorshift64*. Good enough for choosing operations, and deterministic per seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    /// As [`Rng::below`], for what's going to index something.
    pub fn pick(&mut self, bound: usize) -> usize {
        self.below(bound as u64) as usize
    }
}
