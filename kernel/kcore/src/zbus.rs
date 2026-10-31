//! The order a zbus channel tells its observers in, and what that adds up to.
//!
//! A publish goes through the observers named in the channel's declaration, in that order, then
//! those added while running, oldest first. One that can't take the message doesn't stop the
//! others, as in Zephyr: the message is published, and the caller hears that someone missed it.
//! The kernel holds the lock around all this, and supplies what a notification actually does.

/// How many observers a channel can have, counting those added later: one bit each, in a mask.
pub const MAX_OBSERVERS: usize = 32;

/// Which observers of a channel a walk has to tell, by their place in its order. Observers masked
/// for this channel are skipped, and the caller decides about those disabled everywhere.
#[derive(Clone, Copy, Debug)]
pub struct Walk {
    next: usize,
    total: usize,
    masked: u32,
}

impl Walk {
    pub const fn new(total: usize, masked: u32) -> Self {
        Self {
            next: 0,
            total,
            masked,
        }
    }
}

impl Iterator for Walk {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        while self.next < self.total {
            let index = self.next;
            self.next += 1;
            if index >= MAX_OBSERVERS || self.masked & (1 << index) == 0 {
                return Some(index);
            }
        }
        None
    }
}

/// Why an observer couldn't be added or removed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotError {
    AlreadyThere,
    Full,
    NotThere,
}

/// Observers added while running, oldest first, by whatever identifies them to the kernel. It's a
/// compact array, so what's removed closes up, and those after it keep their order.
#[derive(Clone, Copy, Debug)]
pub struct RuntimeSet<E, const N: usize> {
    items: [Option<E>; N],
}

impl<E: Copy, const N: usize> RuntimeSet<E, N> {
    pub const fn new() -> Self {
        Self { items: [None; N] }
    }

    pub fn get(&self, index: usize) -> Option<E> {
        self.items.get(index).copied().flatten()
    }

    pub fn len(&self) -> usize {
        self.items.iter().take_while(|item| item.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn add(&mut self, item: E, same: impl Fn(&E) -> bool) -> Result<(), SlotError> {
        if self.items.iter().flatten().any(same) {
            return Err(SlotError::AlreadyThere);
        }
        let free = self.len();
        *self.items.get_mut(free).ok_or(SlotError::Full)? = Some(item);
        Ok(())
    }

    pub fn remove(&mut self, same: impl Fn(&E) -> bool) -> Result<(), SlotError> {
        let at = self.items.iter().flatten().position(same).ok_or(SlotError::NotThere)?;
        self.items[at..].rotate_left(1);
        self.items[N - 1] = None;
        Ok(())
    }
}

impl<E: Copy, const N: usize> Default for RuntimeSet<E, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// What a walk came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Outcome {
    pub told: u32,
    pub missed: u32,
}

impl Outcome {
    pub const fn new() -> Self {
        Self { told: 0, missed: 0 }
    }

    pub fn record(&mut self, reached: bool) {
        if reached {
            self.told += 1;
        } else {
            self.missed += 1;
        }
    }
}

/// How long is left of a wait until `deadline`, at `now`, for a publish that has several waits to
/// share one timeout. `None` means it never ends. Nothing left is zero, for a last look that
/// doesn't wait, so that a slow publish still reaches any observer with room.
pub const fn remaining(deadline: Option<u64>, now: u64) -> Option<u64> {
    match deadline {
        None => None,
        Some(deadline) => Some(deadline.saturating_sub(now)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    #[test]
    fn walks_in_order_skipping_what_is_masked() {
        let all: Vec<_> = Walk::new(4, 0).collect();
        assert_eq!(all, [0, 1, 2, 3]);
        let some: Vec<_> = Walk::new(4, 0b0101).collect();
        assert_eq!(some, [1, 3]);
        assert_eq!(Walk::new(0, 0).count(), 0);
        assert_eq!(Walk::new(2, u32::MAX).count(), 0);
        // A mask has no bits for those past the end of it, so they're always told.
        let many: Vec<_> = Walk::new(34, u32::MAX).collect();
        assert_eq!(many, [32, 33]);
    }

    #[test]
    fn matches_a_filter_over_random_masks() {
        let mut rng = Rng::new(1);
        for _ in 0..2000 {
            let total = rng.below(33) as usize;
            let mask = rng.next() as u32;
            let got: Vec<_> = Walk::new(total, mask).collect();
            let wanted: Vec<_> = (0..total).filter(|i| mask & (1 << i) == 0).collect();
            assert_eq!(got, wanted);
        }
    }

    #[test]
    fn runtime_set_refuses_duplicates_and_overflow() {
        let mut set = RuntimeSet::<u8, 2>::new();
        assert_eq!(set.add(1, |e| *e == 1), Ok(()));
        assert_eq!(set.add(1, |e| *e == 1), Err(SlotError::AlreadyThere));
        assert_eq!(set.add(2, |e| *e == 2), Ok(()));
        assert_eq!(set.add(3, |e| *e == 3), Err(SlotError::Full));
        assert_eq!(set.remove(|e| *e == 9), Err(SlotError::NotThere));
        assert_eq!(set.remove(|e| *e == 1), Ok(()));
        assert_eq!(set.get(0), Some(2));
        assert_eq!(set.get(1), None);
        assert_eq!(set.get(2), None);
    }

    #[test]
    fn runtime_set_matches_a_vec_under_random_operations() {
        for seed in 0..50 {
            let mut rng = Rng::new(seed);
            let mut set = RuntimeSet::<u8, 5>::new();
            let mut model: Vec<u8> = Vec::new();
            for _ in 0..2000 {
                let item = rng.below(8) as u8;
                if rng.below(2) == 0 {
                    let wanted = if model.contains(&item) {
                        Err(SlotError::AlreadyThere)
                    } else if model.len() == 5 {
                        Err(SlotError::Full)
                    } else {
                        model.push(item);
                        Ok(())
                    };
                    assert_eq!(set.add(item, |e| *e == item), wanted);
                } else {
                    let wanted = match model.iter().position(|e| *e == item) {
                        Some(at) => {
                            model.remove(at);
                            Ok(())
                        }
                        None => Err(SlotError::NotThere),
                    };
                    assert_eq!(set.remove(|e| *e == item), wanted);
                }
                assert_eq!(set.len(), model.len());
                for (i, item) in model.iter().enumerate() {
                    assert_eq!(set.get(i), Some(*item));
                }
            }
        }
    }

    #[test]
    fn counts_who_was_reached() {
        let mut outcome = Outcome::new();
        outcome.record(true);
        outcome.record(false);
        outcome.record(true);
        assert_eq!(outcome, Outcome { told: 2, missed: 1 });
    }

    #[test]
    fn time_left_never_goes_below_zero() {
        assert_eq!(remaining(None, 5), None);
        assert_eq!(remaining(Some(9), 5), Some(4));
        assert_eq!(remaining(Some(5), 5), Some(0));
        assert_eq!(remaining(Some(1), 5), Some(0));
    }
}
