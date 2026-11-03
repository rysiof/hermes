//! A binary min-heap of fixed capacity, after Zephyr's `lib/utils/min_heap.c`, which takes a comparison
//! function: here that's the type's `Ord`, and `core::cmp::Reverse` makes it a max-heap.

#[derive(Debug)]
pub struct MinHeap<T, const N: usize> {
    items: [Option<T>; N],
    len: usize,
}

impl<T: Ord, const N: usize> MinHeap<T, N> {
    pub const fn new() -> Self {
        Self {
            items: [const { None }; N],
            len: 0,
        }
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

    fn less(&self, a: usize, b: usize) -> bool {
        self.items[a] < self.items[b]
    }

    fn sift_up(&mut self, mut at: usize) {
        while at > 0 {
            let parent = (at - 1) / 2;
            if !self.less(at, parent) {
                break;
            }
            self.items.swap(at, parent);
            at = parent;
        }
    }

    fn sift_down(&mut self, mut at: usize) {
        loop {
            let left = 2 * at + 1;
            let right = left + 1;
            let mut least = at;
            if left < self.len && self.less(left, least) {
                least = left;
            }
            if right < self.len && self.less(right, least) {
                least = right;
            }
            if least == at {
                break;
            }
            self.items.swap(at, least);
            at = least;
        }
    }

    /// Adds an item, or gives it back when full.
    pub fn push(&mut self, item: T) -> Result<(), T> {
        if self.is_full() {
            return Err(item);
        }
        self.items[self.len] = Some(item);
        self.len += 1;
        self.sift_up(self.len - 1);
        Ok(())
    }

    pub fn peek(&self) -> Option<&T> {
        self.items.first().and_then(Option::as_ref)
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.remove_at(0)
    }

    fn remove_at(&mut self, at: usize) -> Option<T> {
        self.len -= 1;
        self.items.swap(at, self.len);
        let item = self.items[self.len].take();
        if at < self.len {
            self.sift_down(at);
            self.sift_up(at);
        }
        item
    }

    /// Takes out the first item the predicate is true of, wherever it is.
    pub fn remove_if(&mut self, mut predicate: impl FnMut(&T) -> bool) -> Option<T> {
        let at = self.items[..self.len]
            .iter()
            .position(|item| item.as_ref().is_some_and(&mut predicate))?;
        self.remove_at(at)
    }

    /// Every item, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items[..self.len].iter().filter_map(Option::as_ref)
    }
}

impl<T: Ord, const N: usize> Default for MinHeap<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use core::cmp::Reverse;
    use std::vec::Vec;

    #[test]
    fn full_gives_it_back() {
        let mut heap = MinHeap::<u8, 2>::new();
        heap.push(2).unwrap();
        heap.push(1).unwrap();
        assert_eq!(heap.push(3), Err(3));
        assert_eq!(heap.peek(), Some(&1));
        assert_eq!(heap.pop(), Some(1));
        assert_eq!(heap.pop(), Some(2));
        assert_eq!(heap.pop(), None);
        assert_eq!(heap.peek(), None);
    }

    #[test]
    fn a_zero_sized_one_is_only_full() {
        let mut heap = MinHeap::<u8, 0>::new();
        assert_eq!(heap.push(1), Err(1));
        assert_eq!(heap.peek(), None);
        assert_eq!(heap.pop(), None);
    }

    #[test]
    fn reverse_makes_it_a_max_heap() {
        let mut heap = MinHeap::<Reverse<u8>, 4>::new();
        for value in [1, 9, 4] {
            heap.push(Reverse(value)).unwrap();
        }
        assert_eq!(heap.pop(), Some(Reverse(9)));
    }

    #[test]
    fn against_a_sorted_list() {
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut heap = MinHeap::<u16, 64>::new();
            let mut model: Vec<u16> = Vec::new();
            for _ in 0..3000 {
                match rng.below(5) {
                    0 | 1 => {
                        let value = rng.below(50) as u16;
                        assert_eq!(heap.push(value).is_ok(), model.len() < 64);
                        if model.len() < 64 {
                            let at = model.partition_point(|m| *m <= value);
                            model.insert(at, value);
                        }
                    }
                    2 => {
                        let expected = if model.is_empty() { None } else { Some(model.remove(0)) };
                        assert_eq!(heap.pop(), expected);
                    }
                    3 => {
                        let value = rng.below(50) as u16;
                        let found = heap.remove_if(|item| *item == value);
                        match model.iter().position(|m| *m == value) {
                            Some(at) => {
                                model.remove(at);
                                assert_eq!(found, Some(value));
                            }
                            None => assert_eq!(found, None),
                        }
                    }
                    _ => assert_eq!(heap.peek(), model.first()),
                }
                assert_eq!(heap.len(), model.len());
                let mut seen: Vec<u16> = heap.iter().copied().collect();
                seen.sort_unstable();
                assert_eq!(seen, model);
            }
        }
    }
}
