//! A fixed ring of copyable items, behind message queues, stacks, queues and pipes.
//!
//! The items are plain values, so the kernel can keep a `MaybeUninit<T>` in here for what can't
//! have a default, and all the index arithmetic stays out of its unsafe code.

pub struct Ring<E, const N: usize> {
    items: [E; N],
    head: usize,
    len: usize,
}

impl<E: Copy, const N: usize> Ring<E, N> {
    /// An empty ring. `fill` only takes up the room, and is never handed back.
    pub const fn new(fill: E) -> Self {
        Self {
            items: [fill; N],
            head: 0,
            len: 0,
        }
    }

    pub const fn capacity(&self) -> usize {
        N
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub const fn is_full(&self) -> bool {
        self.len == N
    }

    /// Adds at the back. A full ring gives the item back.
    pub fn push(&mut self, item: E) -> Result<(), E> {
        if self.is_full() {
            return Err(item);
        }
        self.items[(self.head + self.len) % N] = item;
        self.len += 1;
        Ok(())
    }

    /// Removes the oldest item.
    pub fn pop(&mut self) -> Option<E> {
        let item = self.peek()?;
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(item)
    }

    /// Removes the newest item.
    pub fn pop_back(&mut self) -> Option<E> {
        if self.is_empty() {
            return None;
        }
        self.len -= 1;
        Some(self.items[(self.head + self.len) % N])
    }

    /// The oldest item, left in place.
    pub fn peek(&self) -> Option<E> {
        if self.is_empty() {
            None
        } else {
            Some(self.items[self.head])
        }
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Adds as much of `items` as fits, and says how much that was.
    pub fn write(&mut self, items: &[E]) -> usize {
        let mut count = 0;
        for item in items {
            if self.push(*item).is_err() {
                break;
            }
            count += 1;
        }
        count
    }

    /// Removes up to `out.len()` of the oldest items, and says how many.
    pub fn read(&mut self, out: &mut [E]) -> usize {
        let mut count = 0;
        for slot in out {
            let Some(item) = self.pop() else {
                break;
            };
            *slot = item;
            count += 1;
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::VecDeque;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn keeps_order_across_the_wrap() {
        let mut ring = Ring::<u8, 3>::new(0);
        for round in 0..10 {
            assert_eq!(ring.push(round), Ok(()));
            assert_eq!(ring.push(round + 100), Ok(()));
            assert_eq!(ring.pop(), Some(round));
            assert_eq!(ring.pop(), Some(round + 100));
        }
    }

    #[test]
    fn a_full_ring_gives_the_item_back() {
        let mut ring = Ring::<u8, 2>::new(0);
        assert_eq!(ring.write(&[1, 2, 3]), 2);
        assert_eq!(ring.push(9), Err(9));
        assert_eq!(ring.pop_back(), Some(2));
        assert_eq!(ring.pop(), Some(1));
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn matches_a_deque_under_random_operations() {
        for seed in 0..50 {
            let mut rng = Rng::new(seed);
            let mut ring = Ring::<u32, 7>::new(0);
            let mut model = VecDeque::new();
            for op in 0..2000 {
                match rng.below(7) {
                    0 | 1 => {
                        let wanted = if model.len() < 7 { Ok(()) } else { Err(op) };
                        if wanted.is_ok() {
                            model.push_back(op);
                        }
                        assert_eq!(ring.push(op), wanted);
                    }
                    2 => assert_eq!(ring.pop(), model.pop_front()),
                    3 => assert_eq!(ring.pop_back(), model.pop_back()),
                    4 => assert_eq!(ring.peek(), model.front().copied()),
                    5 => {
                        let items: Vec<u32> = (0..rng.below(5) as u32).map(|i| op + i).collect();
                        let count = ring.write(&items);
                        assert_eq!(count, items.len().min(7 - model.len()));
                        model.extend(&items[..count]);
                    }
                    _ => {
                        let mut out = vec![0; rng.below(5) as usize];
                        let count = ring.read(&mut out);
                        assert_eq!(count, out.len().min(model.len()));
                        for item in &out[..count] {
                            assert_eq!(Some(*item), model.pop_front());
                        }
                    }
                }
                assert_eq!(ring.len(), model.len());
                assert_eq!(ring.is_full(), model.len() == 7);
                assert_eq!(ring.is_empty(), model.is_empty());
            }
        }
    }
}
