//! A generator of random-looking numbers, for jitter, backoff, sampling and tests.
//!
//! **This is not cryptographic.** Given a few outputs, anyone can work out the rest, so it's no good
//! for keys, nonces, tokens or anything else someone would gain from guessing.
//!
//! The algorithm is xoshiro128++, by Blackman and Vigna, which is also what Zephyr's
//! `CONFIG_XOSHIRO_RANDOM_GENERATOR` is: 128 bits of state, and a period of 2^128 - 1.

/// xoshiro128++ state, which is never all zero, the one state it would stay in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Xoshiro128PlusPlus {
    state: [u32; 4],
}

impl Xoshiro128PlusPlus {
    /// Takes up to 16 bytes of seed as they are. Fewer, or a state of all zeros, is made up to a
    /// usable state by SplitMix64 on what there is, as its authors recommend, so it's still a
    /// function of the seed.
    pub fn from_seed_bytes(seed: &[u8]) -> Self {
        let mut bytes = [0; 16];
        let count = seed.len().min(16);
        bytes[..count].copy_from_slice(&seed[..count]);
        if count == 16 && bytes != [0; 16] {
            let mut state = [0; 4];
            for (i, word) in state.iter_mut().enumerate() {
                *word = u32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]]);
            }
            return Self { state };
        }
        let mut first = [0; 8];
        first.copy_from_slice(&bytes[..8]);
        Self::from_seed(u64::from_le_bytes(first) ^ (count as u64) << 56)
    }

    /// Expands a small seed, so that similar seeds give nothing alike.
    pub const fn from_seed(seed: u64) -> Self {
        let mut mix = seed;
        let (a, b) = split_mix64(&mut mix);
        let (c, d) = split_mix64(&mut mix);
        let state = [a, b, c, d];
        // It's a bijection over each output, so all four being zero is at most one seed, if that.
        if a == 0 && b == 0 && c == 0 && d == 0 {
            Self { state: [1, 0, 0, 0] }
        } else {
            Self { state }
        }
    }

    pub const fn next_u32(&mut self) -> u32 {
        let [a, b, c, d] = self.state;
        let result = a.wrapping_add(d).rotate_left(7).wrapping_add(a);
        let t = b << 9;
        let c = c ^ a;
        let d = d ^ b;
        let b = b ^ c;
        let a = a ^ d;
        let c = c ^ t;
        let d = d.rotate_left(11);
        self.state = [a, b, c, d];
        result
    }

    /// Fills `out`, using each word's bytes least significant first.
    pub fn fill(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(4) {
            let word = self.next_u32().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }
}

const fn split_mix64(state: &mut u64) -> (u32, u32) {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z as u32, (z >> 32) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;

    const KNOWN: [u32; 10] = [
        641, 1573767, 3222811527, 3517856514, 836907274, 4247214768, 3867114732, 1355841295, 495546011, 621204420,
    ];

    fn from_words(words: [u32; 4]) -> Xoshiro128PlusPlus {
        let mut seed = [0; 16];
        for (i, word) in words.into_iter().enumerate() {
            seed[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        Xoshiro128PlusPlus::from_seed_bytes(&seed)
    }

    #[test]
    fn known_answers_from_the_reference_code() {
        // Run by the authors' xoshiro128plusplus.c, with state {1, 2, 3, 4}.
        let mut generator = from_words([1, 2, 3, 4]);
        for wanted in KNOWN {
            assert_eq!(generator.next_u32(), wanted);
        }
    }

    #[test]
    fn splitmix_gives_its_published_stream() {
        // The first outputs for seed 1234567, as published with the reference code.
        let mut state = 1234567;
        let (low, high) = split_mix64(&mut state);
        assert_eq!(u64::from(high) << 32 | u64::from(low), 6457827717110365317);
        let (low, high) = split_mix64(&mut state);
        assert_eq!(u64::from(high) << 32 | u64::from(low), 3203168211198807973);
    }

    #[test]
    fn a_seed_gives_the_same_stream_and_a_near_one_a_different_one() {
        let mut a = Xoshiro128PlusPlus::from_seed(1);
        let mut b = Xoshiro128PlusPlus::from_seed(1);
        let mut c = Xoshiro128PlusPlus::from_seed(2);
        let mut differ = 0;
        for _ in 0..64 {
            let (x, y) = (a.next_u32(), c.next_u32());
            assert_eq!(x, b.next_u32());
            differ += u32::from(x != y);
        }
        assert!(differ > 60);
    }

    #[test]
    fn all_zeros_is_not_a_seed_it_can_stay_stuck_on() {
        let mut generator = Xoshiro128PlusPlus::from_seed_bytes(&[0; 16]);
        assert_ne!(generator.state, [0; 4]);
        let mut generator2 = Xoshiro128PlusPlus::from_seed_bytes(&[]);
        assert_ne!(generator2.state, [0; 4]);
        assert!((0..8).any(|_| generator.next_u32() != 0));
        assert!((0..8).any(|_| generator2.next_u32() != 0));
    }

    #[test]
    fn short_seeds_count() {
        let a = Xoshiro128PlusPlus::from_seed_bytes(&[1, 2, 3]);
        let b = Xoshiro128PlusPlus::from_seed_bytes(&[1, 2, 4]);
        // Trailing zeros still make a different seed from none at all.
        let c = Xoshiro128PlusPlus::from_seed_bytes(&[1, 2, 3, 0]);
        assert_ne!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn filling_goes_a_word_at_a_time_and_copes_with_any_length() {
        let mut a = from_words([1, 2, 3, 4]);
        let mut out = [0; 6];
        a.fill(&mut out);
        let mut b = from_words([1, 2, 3, 4]);
        let first = b.next_u32().to_le_bytes();
        let second = b.next_u32().to_le_bytes();
        assert_eq!(out[..4], first);
        assert_eq!(out[4..], second[..2]);
        a.fill(&mut []);
        assert_eq!(a.next_u32(), b.next_u32());
    }

    #[test]
    fn its_bits_are_about_half_set_and_its_bytes_all_turn_up() {
        let mut generator = Xoshiro128PlusPlus::from_seed(7);
        let mut ones = [0u32; 32];
        let mut seen = [false; 256];
        const ROUNDS: u32 = 20_000;
        for _ in 0..ROUNDS {
            let value = generator.next_u32();
            for (bit, count) in ones.iter_mut().enumerate() {
                *count += value >> bit & 1;
            }
            seen[(value >> 7 & 0xff) as usize] = true;
        }
        for count in ones {
            assert!((ROUNDS * 47 / 100..ROUNDS * 53 / 100).contains(&count), "{}", count);
        }
        assert_eq!(seen, vec![true; 256][..]);
    }
}
