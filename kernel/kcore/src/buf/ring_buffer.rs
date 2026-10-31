//! Rings of bytes, as Zephyr's `ring_buf`: copy in and out, or claim the memory and work in place, and
//! rings of records of 32-bit words, as its item mode. `sync::ring::Ring` is the plain ring of values
//! under queues. Logging's queue of records keeps its bytes in one of these.

/// `N` bytes in a ring.
#[derive(Clone, Copy, Debug)]
pub struct RingBuffer<const N: usize> {
    bytes: [u8; N],
    /// Where the oldest byte is.
    head: usize,
    /// How many there are, not counting those claimed but not finished.
    len: usize,
    /// Claimed for writing, after `len`.
    put_claimed: usize,
    /// Claimed for reading, from `head`.
    get_claimed: usize,
}

/// More was given back than had been claimed, so nothing changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NotClaimed;

impl<const N: usize> RingBuffer<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            head: 0,
            len: 0,
            put_claimed: 0,
            get_claimed: 0,
        }
    }

    pub const fn capacity(&self) -> usize {
        N
    }

    /// Bytes that can be read, including any claimed for reading.
    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Bytes that can be written, not counting any claimed for writing.
    pub const fn space(&self) -> usize {
        N - self.len - self.put_claimed
    }

    pub fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
        self.put_claimed = 0;
        self.get_claimed = 0;
    }

    const fn wrap(index: usize) -> usize {
        if index >= N { index - N } else { index }
    }

    /// Adds as much of `data` as fits, and says how much that was. Nothing can be added this way
    /// while some is claimed, which would put it ahead of what's being written.
    pub fn put(&mut self, data: &[u8]) -> usize {
        if self.put_claimed > 0 {
            return 0;
        }
        let count = data.len().min(self.space());
        let at = Self::wrap(self.head + self.len);
        let first = count.min(N - at);
        self.bytes[at..at + first].copy_from_slice(&data[..first]);
        self.bytes[..count - first].copy_from_slice(&data[first..count]);
        self.len += count;
        count
    }

    /// Copies out up to `out.len()` bytes from `offset` bytes in, leaving them there, and says how
    /// many. It takes no account of claims.
    pub fn peek_at(&self, offset: usize, out: &mut [u8]) -> usize {
        let count = out.len().min(self.len.saturating_sub(offset));
        if count == 0 {
            return 0;
        }
        let at = Self::wrap(self.head + offset);
        let first = count.min(N - at);
        out[..first].copy_from_slice(&self.bytes[at..at + first]);
        out[first..count].copy_from_slice(&self.bytes[..count - first]);
        count
    }

    /// Copies out the oldest bytes, leaving them there, and says how many.
    pub fn peek(&self, out: &mut [u8]) -> usize {
        self.peek_at(0, out)
    }

    /// Removes up to `count` of the oldest bytes, and says how many. Nothing can be removed while
    /// some is claimed for reading.
    pub fn skip(&mut self, count: usize) -> usize {
        if self.get_claimed > 0 {
            return 0;
        }
        let count = count.min(self.len);
        self.head = Self::wrap(self.head + count);
        self.len -= count;
        count
    }

    /// Takes out the oldest bytes, and says how many.
    pub fn get(&mut self, out: &mut [u8]) -> usize {
        if self.get_claimed > 0 {
            return 0;
        }
        let count = self.peek(out);
        self.skip(count)
    }

    /// Memory to write into in place, of up to `want` bytes. It's less if that's all the room there is,
    /// or the end of the ring is that close, so it may take a second claim to get the rest. Nothing is
    /// readable until [`RingBuffer::put_finish`].
    pub fn put_claim(&mut self, want: usize) -> &mut [u8] {
        let at = Self::wrap(self.head + self.len + self.put_claimed);
        let count = want.min(self.space()).min(N - at);
        self.put_claimed += count;
        &mut self.bytes[at..at + count]
    }

    /// Makes the first `count` bytes of what's claimed readable, and gives back the rest.
    pub fn put_finish(&mut self, count: usize) -> Result<(), NotClaimed> {
        if count > self.put_claimed {
            return Err(NotClaimed);
        }
        self.len += count;
        self.put_claimed = 0;
        Ok(())
    }

    /// The oldest bytes to read in place, up to `want` of them. As with writing, it may take a second
    /// claim to get them all. They stay there until [`RingBuffer::get_finish`].
    pub fn get_claim(&mut self, want: usize) -> &[u8] {
        let at = Self::wrap(self.head + self.get_claimed);
        let count = want.min(self.len - self.get_claimed).min(N - at);
        self.get_claimed += count;
        &self.bytes[at..at + count]
    }

    /// Removes the first `count` bytes of what's claimed, and leaves the rest as if never claimed.
    pub fn get_finish(&mut self, count: usize) -> Result<(), NotClaimed> {
        if count > self.get_claimed {
            return Err(NotClaimed);
        }
        self.head = Self::wrap(self.head + count);
        self.len -= count;
        self.get_claimed = 0;
        Ok(())
    }
}

impl<const N: usize> Default for RingBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Why a record couldn't go in or come out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ItemError {
    /// There's no room for it, or it's more words than a record can hold.
    NoRoom,
    /// Nothing's there.
    Empty,
    /// The oldest record is this many words, which is more than was offered, so it's still there.
    TooSmall(usize),
}

/// The start of a record, other than its words.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Item {
    pub kind: u16,
    pub value: u8,
    pub words: usize,
}

/// Records in a ring of `N` 32-bit words: each a kind, a small value and up to 255 words of its own,
/// taking up one word more than that.
#[derive(Clone, Copy, Debug)]
pub struct ItemRing<const N: usize> {
    words: [u32; N],
    head: usize,
    len: usize,
}

impl<const N: usize> ItemRing<N> {
    /// The longest a record can be.
    pub const MAX_WORDS: usize = 255;

    pub const fn new() -> Self {
        Self {
            words: [0; N],
            head: 0,
            len: 0,
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Words that aren't in use. A record takes one more than it holds.
    pub const fn space(&self) -> usize {
        N - self.len
    }

    pub fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    pub fn put(&mut self, kind: u16, value: u8, data: &[u32]) -> Result<(), ItemError> {
        if data.len() > Self::MAX_WORDS || data.len() + 1 > self.space() {
            return Err(ItemError::NoRoom);
        }
        let header = u32::from(kind) << 16 | u32::from(value) << 8 | data.len() as u32;
        let mut at = (self.head + self.len) % N;
        for word in core::iter::once(&header).chain(data) {
            self.words[at] = *word;
            at = (at + 1) % N;
        }
        self.len += data.len() + 1;
        Ok(())
    }

    pub fn get(&mut self, out: &mut [u32]) -> Result<Item, ItemError> {
        if self.is_empty() {
            return Err(ItemError::Empty);
        }
        let header = self.words[self.head];
        let words = (header & 0xff) as usize;
        if words > out.len() {
            return Err(ItemError::TooSmall(words));
        }
        for (i, word) in out[..words].iter_mut().enumerate() {
            *word = self.words[(self.head + 1 + i) % N];
        }
        self.head = (self.head + 1 + words) % N;
        self.len -= 1 + words;
        Ok(Item {
            kind: (header >> 16) as u16,
            value: (header >> 8) as u8,
            words,
        })
    }
}

impl<const N: usize> Default for ItemRing<N> {
    fn default() -> Self {
        Self::new()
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
    fn copies_across_the_wrap() {
        let mut ring = RingBuffer::<5>::new();
        assert_eq!(ring.put(&[1, 2, 3, 4]), 4);
        let mut out = [0; 3];
        assert_eq!(ring.get(&mut out), 3);
        assert_eq!(out, [1, 2, 3]);
        assert_eq!(ring.put(&[5, 6, 7, 8, 9]), 4);
        assert_eq!(ring.space(), 0);
        let mut out = [0; 9];
        assert_eq!(ring.peek(&mut out), 5);
        assert_eq!(ring.get(&mut out), 5);
        assert_eq!(out[..5], [4, 5, 6, 7, 8]);
        assert!(ring.is_empty());
    }

    #[test]
    fn a_claim_at_the_end_is_cut_short_and_the_next_gets_the_rest() {
        let mut ring = RingBuffer::<4>::new();
        assert_eq!(ring.put(&[0, 0, 0]), 3);
        assert_eq!(ring.skip(3), 3);
        let first = ring.put_claim(3);
        assert_eq!(first.len(), 1);
        first[0] = 1;
        let second = ring.put_claim(2);
        assert_eq!(second.len(), 2);
        second.copy_from_slice(&[2, 3]);
        // Nothing to read until it's finished.
        assert_eq!(ring.len(), 0);
        assert_eq!(ring.space(), 1);
        ring.put_finish(3).unwrap();
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.get_claim(3), [1]);
        assert_eq!(ring.get_claim(3), [2, 3]);
        assert_eq!(ring.get_claim(3), [0u8; 0]);
        ring.get_finish(2).unwrap();
        // What wasn't finished can be claimed again.
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.get_claim(3), [3]);
    }

    #[test]
    fn finishing_more_than_was_claimed_is_refused() {
        let mut ring = RingBuffer::<4>::new();
        ring.put_claim(2);
        assert_eq!(ring.put_finish(3), Err(NotClaimed));
        ring.put_finish(2).unwrap();
        ring.get_claim(1);
        assert_eq!(ring.get_finish(2), Err(NotClaimed));
        ring.get_finish(1).unwrap();
        assert_eq!(ring.len(), 1);
    }

    #[test]
    fn plain_copies_wait_for_claims_on_their_side() {
        let mut ring = RingBuffer::<4>::new();
        ring.put_claim(1);
        assert_eq!(ring.put(&[1]), 0);
        ring.put_finish(1).unwrap();
        ring.get_claim(1);
        let mut out = [0];
        assert_eq!(ring.get(&mut out), 0);
        assert_eq!(ring.skip(1), 0);
    }

    #[test]
    fn matches_a_deque_under_random_operations() {
        for seed in 0..100 {
            let mut rng = Rng::new(seed);
            let mut ring = RingBuffer::<13>::new();
            let mut model: VecDeque<u8> = VecDeque::new();
            let mut next = 0u8;
            for _ in 0..3000 {
                match rng.below(7) {
                    0 | 1 => {
                        let data: Vec<u8> = (0..rng.below(9))
                            .map(|_| {
                                next = next.wrapping_add(1);
                                next
                            })
                            .collect();
                        let count = ring.put(&data);
                        assert_eq!(count, data.len().min(13 - model.len()));
                        model.extend(&data[..count]);
                    }
                    2 | 3 => {
                        let mut out = vec![0; rng.below(9) as usize];
                        let count = ring.get(&mut out);
                        assert_eq!(count, out.len().min(model.len()));
                        for byte in &out[..count] {
                            assert_eq!(Some(*byte), model.pop_front());
                        }
                    }
                    4 => {
                        // Claims in up to two parts, some of which gets written.
                        let (want, keep) = (rng.below(9) as usize, rng.below(9) as usize);
                        let mut written = Vec::new();
                        for _ in 0..2 {
                            for byte in ring.put_claim(want) {
                                next = next.wrapping_add(1);
                                *byte = next;
                                written.push(next);
                            }
                        }
                        assert!(written.len() <= 13 - model.len());
                        let keep = keep.min(written.len());
                        ring.put_finish(keep).unwrap();
                        model.extend(&written[..keep]);
                    }
                    5 => {
                        let (want, keep) = (rng.below(9) as usize, rng.below(9) as usize);
                        let mut seen = Vec::new();
                        for _ in 0..2 {
                            seen.extend_from_slice(ring.get_claim(want));
                        }
                        let wanted: Vec<u8> = model.iter().take(seen.len()).copied().collect();
                        assert_eq!(seen, wanted);
                        assert!(seen.len() <= model.len());
                        let keep = keep.min(seen.len());
                        ring.get_finish(keep).unwrap();
                        model.drain(..keep);
                    }
                    _ => {
                        let offset = rng.below(6) as usize;
                        let mut out = vec![0; rng.below(9) as usize];
                        let count = ring.peek_at(offset, &mut out);
                        let wanted: Vec<u8> = model.iter().skip(offset).take(out.len()).copied().collect();
                        assert_eq!(out[..count], wanted[..]);
                    }
                }
                assert_eq!(ring.len(), model.len());
                assert_eq!(ring.space(), 13 - model.len());
            }
        }
    }

    #[test]
    fn records_come_back_as_they_went_in() {
        let mut ring = ItemRing::<8>::new();
        ring.put(0xabcd, 0xef, &[1, 2, 3]).unwrap();
        ring.put(1, 2, &[]).unwrap();
        // Three words left, and a record of three more needs four.
        assert_eq!(ring.put(5, 5, &[1, 2, 3]), Err(ItemError::NoRoom));
        assert_eq!(ring.space(), 3);
        let mut out = [0; 2];
        assert_eq!(ring.get(&mut out), Err(ItemError::TooSmall(3)));
        let mut out = [0; 4];
        let item = ring.get(&mut out).unwrap();
        assert_eq!(
            item,
            Item {
                kind: 0xabcd,
                value: 0xef,
                words: 3
            }
        );
        assert_eq!(out[..3], [1, 2, 3]);
        // Across the wrap.
        ring.put(7, 8, &[4, 5, 6, 7, 8]).unwrap();
        assert_eq!(ring.get(&mut out).unwrap().words, 0);
        let mut out = [0; 5];
        assert_eq!(ring.get(&mut out).unwrap().words, 5);
        assert_eq!(out, [4, 5, 6, 7, 8]);
        assert_eq!(ring.get(&mut out), Err(ItemError::Empty));
    }

    #[test]
    fn a_record_can_only_be_so_long() {
        let mut ring = ItemRing::<300>::new();
        assert_eq!(ring.put(0, 0, &[0; 256]), Err(ItemError::NoRoom));
        ring.put(0, 0, &[9; 255]).unwrap();
        let mut out = [0; 255];
        assert_eq!(ring.get(&mut out).unwrap().words, 255);
        assert_eq!(out[254], 9);
    }

    #[test]
    fn items_match_a_deque_under_random_operations() {
        for seed in 0..100 {
            let mut rng = Rng::new(seed);
            let mut ring = ItemRing::<16>::new();
            let mut model: VecDeque<(u16, u8, Vec<u32>)> = VecDeque::new();
            for _ in 0..3000 {
                let used: usize = model.iter().map(|m| m.2.len() + 1).sum();
                if rng.below(2) == 0 {
                    let (kind, value) = (rng.next() as u16, rng.next() as u8);
                    let data: Vec<u32> = (0..rng.below(6)).map(|_| rng.next() as u32).collect();
                    let result = ring.put(kind, value, &data);
                    if used + data.len() < 16 {
                        assert_eq!(result, Ok(()));
                        model.push_back((kind, value, data));
                    } else {
                        assert_eq!(result, Err(ItemError::NoRoom));
                    }
                } else {
                    let mut out = [0; 3];
                    match (ring.get(&mut out), model.front()) {
                        (Err(ItemError::Empty), None) => {}
                        (Err(ItemError::TooSmall(words)), Some(front)) => {
                            assert_eq!(words, front.2.len());
                            assert!(words > 3);
                            let mut longer = [0; 8];
                            let item = ring.get(&mut longer).unwrap();
                            assert_eq!(longer[..item.words], front.2[..]);
                            model.pop_front();
                        }
                        (Ok(item), Some(front)) => {
                            assert_eq!((item.kind, item.value), (front.0, front.1));
                            assert_eq!(out[..item.words], front.2[..]);
                            model.pop_front();
                        }
                        (got, wanted) => panic!("{:?} and {:?}", got, wanted),
                    }
                }
            }
        }
    }
}
