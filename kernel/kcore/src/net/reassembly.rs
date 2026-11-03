//! Putting fragments back together, for both versions of IP.
//!
//! Someone sending fragments can make this do whatever they like with its memory, so it's strict: a
//! datagram that overlaps itself is thrown away rather than guessed at, as RFC 5722 asks and as closes off
//! the tiny-fragment attacks of RFC 1858. Exact repeats are fine, as the network can duplicate things.
//! A datagram takes a fixed number of disjoint pieces at most, whether or not they'd eventually fit,
//! and one in too many pieces goes. So a slot takes bounded memory and bounded time per fragment.

use core::net::{IpAddr, Ipv4Addr};

/// How many pieces with gaps between them one datagram can be in at once. In order, it's always one.
const PIECES: usize = 16;

/// What identifies a datagram being put back together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FragmentKey {
    pub src: IpAddr,
    pub dst: IpAddr,
    pub id: u32,
    pub protocol: u8,
}

/// One fragment's place in its datagram.
#[derive(Clone, Copy, Debug)]
pub struct Fragment<'a> {
    pub offset: usize,
    pub more: bool,
    pub data: &'a [u8],
}

/// What a fragment did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It's been kept, and there's more to come.
    Kept,
    /// That was the last missing piece, of a datagram of this many bytes, in this slot.
    Complete { slot: usize, length: usize },
    /// It made no sense, and if it was part of a datagram that's gone too.
    Dropped,
}

#[derive(Clone, Copy, Debug)]
struct Slot<const SIZE: usize> {
    used: bool,
    key: FragmentKey,
    started: u64,
    /// As given by the fragment with no more behind it, once that's come.
    total: Option<usize>,
    pieces: [(u32, u32); PIECES],
    count: usize,
    data: [u8; SIZE],
}

/// `SLOTS` datagrams at a time, each up to `SIZE` bytes.
#[derive(Clone, Copy, Debug)]
pub struct Reassembler<const SLOTS: usize, const SIZE: usize> {
    slots: [Slot<SIZE>; SLOTS],
    timeout: u64,
    timed_out: u32,
}

const NO_KEY: FragmentKey = FragmentKey {
    src: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    dst: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    id: 0,
    protocol: 0,
};

impl<const SIZE: usize> Slot<SIZE> {
    /// Adds a piece, keeping them in order and merged. False if it overlaps something else there, or
    /// would make too many.
    fn add_piece(&mut self, start: u32, end: u32) -> bool {
        let mut at = 0;
        while at < self.count && self.pieces[at].1 <= start {
            // A piece ending where this starts sorts before it, so they merge below.
            at += 1;
        }
        if at < self.count && self.pieces[at].0 < end {
            return false;
        }
        let touches_before = at > 0 && self.pieces[at - 1].1 == start;
        let touches_after = at < self.count && self.pieces[at].0 == end;
        match (touches_before, touches_after) {
            (true, true) => {
                self.pieces[at - 1].1 = self.pieces[at].1;
                self.pieces.copy_within(at + 1..self.count, at);
                self.count -= 1;
            }
            (true, false) => self.pieces[at - 1].1 = end,
            (false, true) => self.pieces[at].0 = start,
            (false, false) => {
                if self.count == PIECES {
                    return false;
                }
                self.pieces.copy_within(at..self.count, at + 1);
                self.pieces[at] = (start, end);
                self.count += 1;
            }
        }
        true
    }

    /// Whether this is exactly what's already here, byte for byte.
    fn is_repeat(&self, start: u32, end: u32, data: &[u8]) -> bool {
        self.pieces[..self.count]
            .iter()
            .any(|&(from, to)| from <= start && end <= to)
            && self.data.get(start as usize..end as usize) == Some(data)
    }
}

impl<const SLOTS: usize, const SIZE: usize> Reassembler<SLOTS, SIZE> {
    pub const fn new(timeout: u64) -> Self {
        Self {
            slots: [Slot {
                used: false,
                key: NO_KEY,
                started: 0,
                total: None,
                pieces: [(0, 0); PIECES],
                count: 0,
                data: [0; SIZE],
            }; SLOTS],
            timeout,
            timed_out: 0,
        }
    }

    /// How many datagrams have been given up on for taking too long.
    pub fn timed_out(&self) -> u32 {
        self.timed_out
    }

    /// How many datagrams are in progress.
    pub fn in_progress(&self) -> usize {
        self.slots.iter().filter(|s| s.used).count()
    }

    /// Forgets those that have taken too long.
    pub fn expire(&mut self, now: u64) {
        for slot in &mut self.slots {
            if slot.used && now.saturating_sub(slot.started) >= self.timeout {
                slot.used = false;
                self.timed_out += 1;
            }
        }
    }

    fn slot_for(&mut self, key: FragmentKey, now: u64) -> Option<usize> {
        if let Some(index) = self.slots.iter().position(|s| s.used && s.key == key) {
            return Some(index);
        }
        let index = self.slots.iter().position(|s| !s.used).or_else(|| {
            // All are in use. Waiting for the oldest would let anyone hold them all up for the
            // timeout's whole length just by sending a first fragment now and then.
            let mut oldest = None;
            for (index, slot) in self.slots.iter().enumerate() {
                if oldest.is_none_or(|(_, started)| slot.started < started) {
                    oldest = Some((index, slot.started));
                }
            }
            oldest.map(|(index, _)| index)
        })?;
        let slot = &mut self.slots[index];
        slot.used = true;
        slot.key = key;
        slot.started = now;
        slot.total = None;
        slot.count = 0;
        Some(index)
    }

    /// Takes in a fragment.
    pub fn add(&mut self, key: FragmentKey, fragment: Fragment<'_>, now: u64) -> Outcome {
        let Some(index) = self.slot_for(key, now) else {
            return Outcome::Dropped;
        };
        let slot = &mut self.slots[index];
        let length = fragment.data.len();
        let end = fragment.offset + length;
        // Every fragment but the last has to be a whole number of 8-byte units, and none can be empty
        // or past what this can hold.
        if length == 0
            || end > SIZE
            || (fragment.more && !length.is_multiple_of(8))
            || !fragment.offset.is_multiple_of(8)
        {
            slot.used = false;
            return Outcome::Dropped;
        }
        let (start, end32) = (fragment.offset as u32, end as u32);
        if slot.is_repeat(start, end32, fragment.data) {
            if !fragment.more && slot.total.is_some_and(|total| total != end) {
                slot.used = false;
                return Outcome::Dropped;
            }
            return Outcome::Kept;
        }
        if !slot.add_piece(start, end32) {
            slot.used = false;
            return Outcome::Dropped;
        }
        match slot.total {
            // Two different ends, or data past the end.
            Some(total) if end > total || (!fragment.more && end != total) => {
                slot.used = false;
                return Outcome::Dropped;
            }
            None if !fragment.more => {
                if slot.pieces[..slot.count].iter().any(|&(_, to)| to as usize > end) {
                    slot.used = false;
                    return Outcome::Dropped;
                }
                slot.total = Some(end);
            }
            _ => {}
        }
        slot.data[fragment.offset..end].copy_from_slice(fragment.data);
        match slot.total {
            Some(total) if slot.count == 1 && slot.pieces[0] == (0, total as u32) => Outcome::Complete {
                slot: index,
                length: total,
            },
            _ => Outcome::Kept,
        }
    }

    /// Hands over a completed datagram, which frees its slot. `out` must be able to take it.
    pub fn take(&mut self, slot: usize, length: usize, out: &mut [u8]) {
        out[..length].copy_from_slice(&self.slots[slot].data[..length]);
        self.slots[slot].used = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    type R = Reassembler<2, 4096>;

    fn key(id: u32) -> FragmentKey {
        FragmentKey { id, ..NO_KEY }
    }

    fn pattern(length: usize) -> Vec<u8> {
        (0..length).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn new_reassembler() -> std::boxed::Box<R> {
        std::boxed::Box::new(R::new(1000))
    }

    fn piece(data: &[u8], offset: usize, length: usize) -> Fragment<'_> {
        Fragment {
            offset,
            more: offset + length < data.len(),
            data: &data[offset..offset + length],
        }
    }

    fn finished(r: &mut R, outcome: Outcome) -> Vec<u8> {
        let Outcome::Complete { slot, length } = outcome else {
            panic!("{outcome:?}");
        };
        let mut out = vec![0; length];
        r.take(slot, length, &mut out);
        out
    }

    #[test]
    fn fragments_in_order_make_the_datagram() {
        let mut r = new_reassembler();
        let data = pattern(1000);
        assert_eq!(r.add(key(1), piece(&data, 0, 400), 0), Outcome::Kept);
        assert_eq!(r.add(key(1), piece(&data, 400, 400), 0), Outcome::Kept);
        let done = r.add(key(1), piece(&data, 800, 200), 0);
        assert_eq!(finished(&mut r, done), data);
        assert_eq!(r.in_progress(), 0);
    }

    #[test]
    fn fragments_in_any_order_make_the_datagram() {
        let mut rng = Rng::new(4);
        for _ in 0..500 {
            let mut r = new_reassembler();
            let data = pattern(8 * (1 + rng.below(400) as usize) + rng.below(8) as usize);
            let mut pieces = Vec::new();
            let mut at = 0;
            while at < data.len() {
                let length = (8 * (1 + rng.below(40) as usize)).min(data.len() - at);
                pieces.push((at, length));
                at += length;
            }
            for i in (1..pieces.len()).rev() {
                pieces.swap(i, rng.below(i as u64 + 1) as usize);
            }
            let (last, rest) = pieces.split_last().unwrap();
            let mut gave_up = false;
            for &(offset, length) in rest {
                match r.add(key(1), piece(&data, offset, length), 0) {
                    Outcome::Kept => {}
                    // More than PIECES apart at once, which is within what it may refuse.
                    Outcome::Dropped => gave_up = true,
                    Outcome::Complete { .. } => panic!("finished with a piece missing"),
                }
                if gave_up {
                    break;
                }
            }
            if !gave_up {
                let done = r.add(key(1), piece(&data, last.0, last.1), 0);
                assert_eq!(finished(&mut r, done), data);
            }
        }
    }

    #[test]
    fn a_repeat_changes_nothing() {
        let mut r = new_reassembler();
        let data = pattern(800);
        assert_eq!(r.add(key(1), piece(&data, 0, 400), 0), Outcome::Kept);
        assert_eq!(r.add(key(1), piece(&data, 0, 400), 0), Outcome::Kept);
        let done = r.add(key(1), piece(&data, 400, 400), 0);
        assert_eq!(finished(&mut r, done), data);
    }

    #[test]
    fn an_overlap_that_differs_loses_the_datagram() {
        let mut r = new_reassembler();
        let data = pattern(800);
        let mut other = data.clone();
        other[10] ^= 1;
        assert_eq!(r.add(key(1), piece(&data, 0, 400), 0), Outcome::Kept);
        assert_eq!(r.add(key(1), piece(&other, 0, 400), 0), Outcome::Dropped);
        assert_eq!(r.in_progress(), 0);
        assert_eq!(r.add(key(2), piece(&data, 0, 400), 0), Outcome::Kept);
        assert_eq!(r.add(key(2), piece(&data, 200, 400), 0), Outcome::Dropped);
        assert_eq!(r.in_progress(), 0);
    }

    #[test]
    fn a_fragment_rewriting_a_finished_header_cant_get_through() {
        // Tiny-fragment attacks work by having a later piece replace part of an earlier one.
        let mut r = new_reassembler();
        let data = pattern(64);
        assert_eq!(r.add(key(1), piece(&data, 0, 8), 0), Outcome::Kept);
        assert_eq!(
            r.add(
                key(1),
                Fragment {
                    offset: 0,
                    more: true,
                    data: &[0xee; 16]
                },
                0
            ),
            Outcome::Dropped
        );
    }

    #[test]
    fn bad_sizes_lose_the_datagram() {
        let data = pattern(800);
        let refused = [
            Fragment {
                offset: 0,
                more: true,
                data: &data[..7],
            },
            Fragment {
                offset: 3,
                more: true,
                data: &data[..8],
            },
            Fragment {
                offset: 0,
                more: true,
                data: &data[..0],
            },
            Fragment {
                offset: 4096,
                more: false,
                data: &data[..1],
            },
            Fragment {
                offset: 4088,
                more: false,
                data: &data[..9],
            },
        ];
        for fragment in refused {
            let mut r = new_reassembler();
            assert_eq!(r.add(key(1), fragment, 0), Outcome::Dropped, "{fragment:?}");
            assert_eq!(r.in_progress(), 0);
        }
    }

    #[test]
    fn the_largest_it_can_hold_fits() {
        let mut r = new_reassembler();
        let data = pattern(4096);
        assert_eq!(r.add(key(1), piece(&data, 0, 2048), 0), Outcome::Kept);
        let done = r.add(key(1), piece(&data, 2048, 2048), 0);
        assert_eq!(finished(&mut r, done), data);
    }

    #[test]
    fn two_different_ends_lose_the_datagram() {
        let mut r = new_reassembler();
        let data = pattern(800);
        assert_eq!(r.add(key(1), piece(&data, 400, 400), 0), Outcome::Kept);
        assert_eq!(
            r.add(
                key(1),
                Fragment {
                    offset: 0,
                    more: false,
                    data: &data[..16]
                },
                0
            ),
            Outcome::Dropped
        );
        assert_eq!(
            r.add(
                key(2),
                Fragment {
                    offset: 0,
                    more: false,
                    data: &data[..16]
                },
                0
            ),
            Outcome::Complete { slot: 0, length: 16 }
        );
    }

    #[test]
    fn data_past_the_end_loses_the_datagram() {
        let mut r = new_reassembler();
        let data = pattern(800);
        assert_eq!(
            r.add(
                key(1),
                Fragment {
                    offset: 16,
                    more: false,
                    data: &data[..8]
                },
                0
            ),
            Outcome::Kept
        );
        assert_eq!(
            r.add(
                key(1),
                Fragment {
                    offset: 24,
                    more: true,
                    data: &data[..8]
                },
                0
            ),
            Outcome::Dropped
        );
    }

    #[test]
    fn too_many_pieces_lose_the_datagram() {
        let mut r = new_reassembler();
        let data = [0; 8];
        let mut outcome = Outcome::Kept;
        let mut sent = 0;
        while outcome == Outcome::Kept {
            outcome = r.add(
                key(1),
                Fragment {
                    offset: sent * 16,
                    more: true,
                    data: &data,
                },
                0,
            );
            sent += 1;
        }
        assert_eq!(outcome, Outcome::Dropped);
        assert_eq!(sent, PIECES + 1);
        assert_eq!(r.in_progress(), 0);
    }

    #[test]
    fn slots_time_out() {
        let mut r = new_reassembler();
        let data = pattern(800);
        r.add(key(1), piece(&data, 0, 400), 100);
        r.expire(1099);
        assert_eq!(r.in_progress(), 1);
        r.expire(1100);
        assert_eq!(r.in_progress(), 0);
        assert_eq!(r.timed_out(), 1);
        // What came before is gone, so that alone doesn't complete anything.
        assert_eq!(r.add(key(1), piece(&data, 400, 400), 1200), Outcome::Kept);
    }

    #[test]
    fn the_oldest_goes_when_slots_run_out() {
        let mut r = new_reassembler();
        let data = pattern(800);
        r.add(key(1), piece(&data, 0, 400), 0);
        r.add(key(2), piece(&data, 0, 400), 1);
        r.add(key(3), piece(&data, 0, 400), 2);
        assert_eq!(r.in_progress(), 2);
        assert_eq!(r.add(key(1), piece(&data, 400, 400), 3), Outcome::Kept, "started again");
        let done = r.add(key(3), piece(&data, 400, 400), 4);
        assert_eq!(finished(&mut r, done), data);
    }

    #[test]
    fn datagrams_dont_mix() {
        let mut r = new_reassembler();
        let a = pattern(800);
        let b: Vec<u8> = pattern(800).iter().map(|x| x ^ 0xff).collect();
        r.add(key(1), piece(&a, 0, 400), 0);
        r.add(key(2), piece(&b, 0, 400), 0);
        let done = r.add(key(1), piece(&a, 400, 400), 0);
        assert_eq!(finished(&mut r, done), a);
        let done = r.add(key(2), piece(&b, 400, 400), 0);
        assert_eq!(finished(&mut r, done), b);
    }

    #[test]
    fn nothing_anyone_sends_panics_or_comes_out_wrong() {
        let mut rng = Rng::new(5);
        for _ in 0..200 {
            let mut r = new_reassembler();
            // What the sender says in each fragment, against a reference of who sent what.
            for step in 0..2000 {
                let id = rng.below(3) as u32;
                let offset = 8 * rng.below(600) as usize;
                let length = 1 + rng.below(1600) as usize;
                let more = rng.below(2) == 0;
                let data: Vec<u8> = (0..length).map(|i| ((offset + i) as u8) ^ (id as u8)).collect();
                let outcome = r.add(
                    key(id),
                    Fragment {
                        offset,
                        more,
                        data: &data,
                    },
                    step,
                );
                if let Outcome::Complete { slot, length } = outcome {
                    let mut out = vec![0; length];
                    r.take(slot, length, &mut out);
                    for (i, byte) in out.iter().enumerate() {
                        assert_eq!(*byte, (i as u8) ^ (id as u8), "byte {i} of {length}");
                    }
                }
            }
        }
    }
}
