//! The rules of event sets: 32 bits that threads wait on and anything can post to.

use hermes_abi::event_flags;

/// How much of a mask has to be set for a wait to end.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Any,
    All,
}

/// What a thread is waiting for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Wanted {
    pub mask: u32,
    pub mode: Mode,
    /// Clear the bits this wait matched, so that the same event isn't seen twice.
    pub consume: bool,
}

impl Wanted {
    /// Reads what a system call asked for. Flags nobody knows about are refused rather than
    /// ignored, so that one can gain a meaning later without changing what old callers get.
    pub const fn from_flags(mask: u32, flags: u32) -> Option<Self> {
        if flags & !(event_flags::ALL | event_flags::CONSUME) != 0 {
            return None;
        }
        let mode = if flags & event_flags::ALL != 0 {
            Mode::All
        } else {
            Mode::Any
        };
        Some(Self {
            mask,
            mode,
            consume: flags & event_flags::CONSUME != 0,
        })
    }

    pub const fn flags(&self) -> u32 {
        let all = match self.mode {
            Mode::All => event_flags::ALL,
            Mode::Any => 0,
        };
        all | if self.consume { event_flags::CONSUME } else { 0 }
    }

    /// The bits that end this wait, if `bits` holds enough of them. An empty mask never matches,
    /// rather than matching always, as "wait for nothing" can only be a mistake.
    pub const fn matched_by(&self, bits: u32) -> Option<u32> {
        let seen = bits & self.mask;
        let enough = match self.mode {
            Mode::Any => seen != 0,
            Mode::All => seen == self.mask && self.mask != 0,
        };
        if enough { Some(seen) } else { None }
    }
}

/// The current state of a set.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Events(u32);

impl Events {
    pub const fn new() -> Self {
        Self(0)
    }

    pub const fn bits(&self) -> u32 {
        self.0
    }

    /// Sets these bits, leaving the others.
    pub fn post(&mut self, bits: u32) {
        self.0 |= bits;
    }

    /// Makes the set exactly this.
    pub fn set(&mut self, bits: u32) {
        self.0 = bits;
    }

    /// Makes the bits under `mask` as in `bits`, leaving the others.
    pub fn set_masked(&mut self, bits: u32, mask: u32) {
        self.0 = (self.0 & !mask) | (bits & mask);
    }

    pub fn clear(&mut self, bits: u32) {
        self.0 &= !bits;
    }

    /// Ends a wait if it can, consuming what it asked to, and returns the bits it saw. Waiters
    /// offered a post in turn each go through here, so one that consumes hides the bits from
    /// those behind it, and one that doesn't leaves them.
    pub fn take(&mut self, wanted: &Wanted) -> Option<u32> {
        let seen = wanted.matched_by(self.0)?;
        if wanted.consume {
            self.0 &= !seen;
        }
        Some(seen)
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    fn wanted(mask: u32, mode: Mode, consume: bool) -> Wanted {
        Wanted { mask, mode, consume }
    }

    #[test]
    fn any_needs_one_and_all_needs_every_bit() {
        assert_eq!(wanted(0b110, Mode::Any, false).matched_by(0b100), Some(0b100));
        assert_eq!(wanted(0b110, Mode::All, false).matched_by(0b100), None);
        assert_eq!(wanted(0b110, Mode::All, false).matched_by(0b111), Some(0b110));
        assert_eq!(wanted(0b110, Mode::Any, false).matched_by(0b001), None);
    }

    #[test]
    fn flags_survive_the_trip_and_unknown_ones_are_refused() {
        for flags in 0..4 {
            assert_eq!(Wanted::from_flags(1, flags).unwrap().flags(), flags);
        }
        assert_eq!(Wanted::from_flags(1, 4), None);
        assert_eq!(Wanted::from_flags(1, u32::MAX), None);
    }

    #[test]
    fn an_empty_mask_never_matches() {
        assert_eq!(wanted(0, Mode::Any, false).matched_by(u32::MAX), None);
        assert_eq!(wanted(0, Mode::All, false).matched_by(u32::MAX), None);
    }

    #[test]
    fn consuming_hides_bits_from_the_next_waiter() {
        let mut events = Events::new();
        events.post(0b11);
        assert_eq!(events.take(&wanted(0b01, Mode::Any, true)), Some(0b01));
        assert_eq!(events.take(&wanted(0b01, Mode::Any, true)), None);
        assert_eq!(events.take(&wanted(0b11, Mode::Any, false)), Some(0b10));
        assert_eq!(events.bits(), 0b10);
    }

    // The model is a set of bit numbers, and goes one bit at a time.
    fn model_matches(bits: &[bool; 32], mask: u32, all: bool) -> Option<u32> {
        let mut seen = 0;
        let mut missing = false;
        for (bit, set) in bits.iter().enumerate() {
            if mask & (1 << bit) != 0 {
                if *set {
                    seen |= 1 << bit;
                } else {
                    missing = true;
                }
            }
        }
        let ok = if all { !missing && mask != 0 } else { seen != 0 };
        ok.then_some(seen)
    }

    #[test]
    fn matches_a_bit_by_bit_model_under_random_operations() {
        for seed in 0..50 {
            let mut rng = Rng::new(seed);
            let mut events = Events::new();
            let mut model = [false; 32];
            for _ in 0..2000 {
                // Few bits, so that matches actually happen.
                let a = (rng.next() as u32) & 0x8000_00ff;
                let b = (rng.next() as u32) & 0x8000_00ff;
                match rng.below(5) {
                    0 => {
                        events.post(a);
                        for (bit, set) in model.iter_mut().enumerate() {
                            *set |= a & (1 << bit) != 0;
                        }
                    }
                    1 => {
                        events.set(a);
                        for (bit, set) in model.iter_mut().enumerate() {
                            *set = a & (1 << bit) != 0;
                        }
                    }
                    2 => {
                        events.set_masked(a, b);
                        for (bit, set) in model.iter_mut().enumerate() {
                            if b & (1 << bit) != 0 {
                                *set = a & (1 << bit) != 0;
                            }
                        }
                    }
                    3 => {
                        events.clear(a);
                        for (bit, set) in model.iter_mut().enumerate() {
                            *set &= a & (1 << bit) == 0;
                        }
                    }
                    _ => {
                        let all = rng.below(2) == 0;
                        let consume = rng.below(2) == 0;
                        let mode = if all { Mode::All } else { Mode::Any };
                        let expected = model_matches(&model, a, all);
                        assert_eq!(events.take(&wanted(a, mode, consume)), expected);
                        if let (Some(seen), true) = (expected, consume) {
                            for (bit, set) in model.iter_mut().enumerate() {
                                *set &= seen & (1 << bit) == 0;
                            }
                        }
                    }
                }
                let flat: Vec<u32> = (0..32).filter(|bit| model[*bit]).map(|bit| bit as u32).collect();
                let rebuilt = flat.iter().fold(0, |bits, bit| bits | 1u32 << bit);
                assert_eq!(events.bits(), rebuilt);
            }
        }
    }
}
