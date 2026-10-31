//! Where messages wait: a ring of bytes holding records of any length, each after a two-byte
//! length. It only keeps its own books. The kernel holds its lock around every call, which is
//! short, as a push is one copy of one record.
//!
//! When there's no room the newest message goes, and the queue remembers how many have since the
//! last report. The report goes in the queue itself, ahead of the next message accepted, so that
//! a reader sees exactly where the gap was. A report only goes in with that message, as the gap
//! isn't over until then. An empty queue offers one by itself.

use super::record::{DROPPED_MAX, Header, Writer};

const PREFIX: usize = 2;

/// What's gone through a queue since it began.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Totals {
    /// Taken into the queue. Doesn't count reports of drops.
    pub accepted: u64,
    /// Dropped for lack of room.
    pub dropped: u64,
    /// Removed by a reader. Counts reports of drops.
    pub removed: u64,
    /// Evicted by [`Queue::push_evicting`].
    pub evicted: u64,
}

/// A queue of up to `N` bytes of records and their prefixes.
pub struct Queue<const N: usize> {
    bytes: [u8; N],
    /// Where the oldest record starts.
    read: usize,
    /// Bytes in use from there on, wrapping.
    used: usize,
    messages: usize,
    /// Dropped since the last report went in.
    unreported: u32,
    totals: Totals,
}

impl<const N: usize> Queue<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            read: 0,
            used: 0,
            messages: 0,
            unreported: 0,
            totals: Totals {
                accepted: 0,
                dropped: 0,
                removed: 0,
                evicted: 0,
            },
        }
    }

    /// True if there's nothing to read, not even a report of drops.
    pub fn is_empty(&self) -> bool {
        self.messages == 0 && self.unreported == 0
    }

    pub fn totals(&self) -> Totals {
        self.totals
    }

    /// What a record of `len` bytes takes up.
    pub const fn cost(len: usize) -> usize {
        len + PREFIX
    }

    fn room(&self) -> usize {
        N - self.used
    }

    fn append(&mut self, record: &[u8]) {
        let mut at = (self.read + self.used) % N;
        let prefix = (record.len() as u16).to_le_bytes();
        for byte in prefix.iter().chain(record) {
            self.bytes[at] = *byte;
            at = (at + 1) % N;
        }
        self.used += Self::cost(record.len());
        self.messages += 1;
    }

    fn head_len(&self) -> usize {
        let low = self.bytes[self.read];
        let high = self.bytes[(self.read + 1) % N];
        u16::from_le_bytes([low, high]) as usize
    }

    /// Adds a record, unless there's no room for it, and for a report of drops if one is due.
    /// `header` is what such a report would say about itself. Returns whether it went in.
    pub fn push(&mut self, record: &[u8], header: Header) -> bool {
        let mut report = [0; DROPPED_MAX];
        let report_len = if self.unreported > 0 {
            Writer::dropped(&mut report, header, self.unreported)
        } else {
            0
        };
        let needed = Self::cost(record.len()) + if report_len > 0 { Self::cost(report_len) } else { 0 };
        if record.len() > u16::MAX as usize || needed > self.room() {
            self.unreported = self.unreported.saturating_add(1);
            self.totals.dropped += 1;
            return false;
        }
        if report_len > 0 {
            self.append(&report[..report_len]);
            self.unreported = 0;
        }
        self.append(record);
        self.totals.accepted += 1;
        true
    }

    /// Adds a record, removing the oldest to make room. For when what's most recent matters
    /// most. Returns false only if the record couldn't fit even by itself.
    pub fn push_evicting(&mut self, record: &[u8]) -> bool {
        if record.len() > u16::MAX as usize || Self::cost(record.len()) > N {
            self.totals.dropped += 1;
            return false;
        }
        while self.room() < Self::cost(record.len()) {
            self.commit();
            self.totals.removed -= 1;
            self.totals.evicted += 1;
        }
        self.append(record);
        self.totals.accepted += 1;
        true
    }

    /// Copies the oldest record to `out`, leaving it in place until [`Queue::commit`]. If the
    /// queue has nothing but drops to report, the report goes in first, so that it can be read
    /// like anything else. Returns the record's length, which is the most that fits `out`.
    pub fn peek(&mut self, out: &mut [u8], header: Header) -> Option<usize> {
        if self.messages == 0 {
            if self.unreported == 0 {
                return None;
            }
            let mut report = [0; DROPPED_MAX];
            let len = Writer::dropped(&mut report, header, self.unreported);
            if Self::cost(len) > N {
                // Too small a queue to say so. The totals still know.
                self.unreported = 0;
                return None;
            }
            self.append(&report[..len]);
            self.unreported = 0;
        }
        let len = self.head_len().min(out.len());
        for (i, byte) in out[..len].iter_mut().enumerate() {
            *byte = self.bytes[(self.read + PREFIX + i) % N];
        }
        Some(len)
    }

    /// Removes the oldest record, which a reader has finished with.
    pub fn commit(&mut self) {
        if self.messages == 0 {
            return;
        }
        let cost = Self::cost(self.head_len());
        self.read = (self.read + cost) % N;
        self.used -= cost;
        self.messages -= 1;
        self.totals.removed += 1;
    }
}

impl<const N: usize> Default for Queue<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::super::record::{Body, decode};
    use super::*;
    use crate::log::Level;
    use crate::testutil::Rng;
    use core::fmt::Write;
    use std::collections::VecDeque;
    use std::vec;
    use std::vec::Vec;

    const HEADER: Header = Header {
        thread: 1,
        ticks: 100,
        from_isr: false,
    };

    fn message(sequence: u32, padding: usize) -> Vec<u8> {
        let mut buffer = vec![0; 16 + padding + 16];
        let mut writer = Writer::text(&mut buffer, Level::Info, HEADER, "m");
        write!(writer, "{:08}", sequence).unwrap();
        for _ in 0..padding {
            writer.write_char('.').unwrap();
        }
        let len = writer.finish();
        buffer.truncate(len);
        buffer
    }

    fn read<const N: usize>(queue: &mut Queue<N>) -> Option<Vec<u8>> {
        let mut out = vec![0; N];
        let len = queue.peek(&mut out, HEADER)?;
        out.truncate(len);
        queue.commit();
        Some(out)
    }

    #[test]
    fn records_come_out_in_order() {
        let mut queue = Queue::<256>::new();
        assert!(queue.is_empty());
        for sequence in 0..5 {
            assert!(queue.push(&message(sequence, 0), HEADER));
        }
        assert!(!queue.is_empty());
        for sequence in 0..5 {
            assert_eq!(read(&mut queue).unwrap(), message(sequence, 0));
        }
        assert_eq!(read(&mut queue), None);
        assert!(queue.is_empty());
    }

    #[test]
    fn peeking_twice_gives_the_same_record_and_removes_nothing() {
        let mut queue = Queue::<64>::new();
        queue.push(b"abc", HEADER);
        queue.push(b"defg", HEADER);
        let mut out = [0; 8];
        assert_eq!(queue.peek(&mut out, HEADER), Some(3));
        assert_eq!(&out[..3], b"abc");
        assert_eq!(queue.peek(&mut out, HEADER), Some(3));
        queue.commit();
        assert_eq!(queue.peek(&mut out, HEADER), Some(4));
        assert_eq!(&out[..4], b"defg");
        assert_eq!(queue.totals().removed, 1);
    }

    #[test]
    fn a_small_buffer_gets_what_fits() {
        let mut queue = Queue::<64>::new();
        queue.push(b"abcdef", HEADER);
        let mut out = [0; 2];
        assert_eq!(queue.peek(&mut out, HEADER), Some(2));
        assert_eq!(&out, b"ab");
    }

    #[test]
    fn capacity_is_exactly_what_the_cost_says() {
        let record = [7u8; 10];
        let cost = Queue::<120>::cost(10);
        assert_eq!(cost, 12);
        let mut queue = Queue::<120>::new();
        for _ in 0..120 / cost {
            assert!(queue.push(&record, HEADER));
        }
        assert!(!queue.push(&record, HEADER));
        // An exact fit, with no byte wasted, wrapping around.
        queue.commit();
        queue.push(&[0; 8], HEADER);
        // That's dropped, as a report of the first drop has to go in with it and doesn't fit.
        assert_eq!(queue.totals().dropped, 2);
    }

    #[test]
    fn every_drop_is_counted_and_reported_where_it_happened() {
        let record = [1u8; 30];
        let mut queue = Queue::<64>::new();
        assert!(queue.push(&record, HEADER));
        assert!(queue.push(&record, HEADER));
        for _ in 0..7 {
            assert!(!queue.push(&record, HEADER));
        }
        assert_eq!(queue.totals().dropped, 7);
        assert_eq!(read(&mut queue).unwrap(), record);
        assert_eq!(read(&mut queue).unwrap(), record);
        assert!(!queue.is_empty());
        assert!(queue.push(&record, HEADER));
        let report = read(&mut queue).unwrap();
        assert_eq!(decode(&report).unwrap().body, Body::Dropped { count: 7 });
        assert_eq!(read(&mut queue).unwrap(), record);
        assert!(queue.is_empty());
    }

    #[test]
    fn an_empty_queue_with_drops_to_report_offers_one() {
        let record = [1u8; 60];
        let mut queue = Queue::<64>::new();
        queue.push(&record, HEADER);
        queue.push(&record, HEADER);
        assert_eq!(read(&mut queue).unwrap(), record);
        let report = read(&mut queue).unwrap();
        assert_eq!(decode(&report).unwrap().body, Body::Dropped { count: 1 });
        assert_eq!(read(&mut queue), None);
    }

    #[test]
    fn a_message_needing_room_for_its_report_can_be_dropped_too() {
        let mut queue = Queue::<16>::new();
        queue.push(&[1; 12], HEADER);
        queue.push(&[1; 12], HEADER);
        // Room after a read for this message, but not for the report as well.
        queue.commit();
        assert!(!queue.push(&[1; 12], HEADER));
        assert_eq!(queue.totals().dropped, 2);
        let report = read(&mut queue).unwrap();
        assert_eq!(decode(&report).unwrap().body, Body::Dropped { count: 2 });
    }

    #[test]
    fn evicting_keeps_the_newest() {
        let mut queue = Queue::<64>::new();
        for sequence in 0..10 {
            assert!(queue.push_evicting(&message(sequence, 0)));
        }
        let totals = queue.totals();
        assert_eq!(totals.accepted, 10);
        assert_eq!(totals.dropped, 0);
        assert_eq!(totals.removed, 0);
        let mut kept = Vec::new();
        while let Some(record) = read(&mut queue) {
            kept.push(record);
        }
        assert_eq!(kept.len() as u64, 10 - totals.evicted);
        assert_eq!(kept.last().unwrap(), &message(9, 0));
        assert_eq!(kept[0], message(10 - kept.len() as u32, 0));
    }

    #[test]
    fn a_record_too_big_for_the_queue_is_refused() {
        let mut queue = Queue::<8>::new();
        assert!(!queue.push(&[0; 7], HEADER));
        assert!(!queue.push_evicting(&[0; 7]));
        assert!(queue.push_evicting(&[0; 6]));
        assert_eq!(queue.totals().dropped, 2);
    }

    #[test]
    fn commit_on_empty_does_nothing() {
        let mut queue = Queue::<8>::new();
        queue.commit();
        assert_eq!(queue.totals().removed, 0);
    }

    /// What a queue ought to do, with no wrapping to get wrong.
    #[derive(Default)]
    struct Model {
        items: VecDeque<Vec<u8>>,
        used: usize,
        capacity: usize,
        unreported: u32,
        accepted: u64,
        dropped: u64,
        removed: u64,
    }

    impl Model {
        fn push(&mut self, record: &[u8]) -> bool {
            let report = if self.unreported > 0 {
                let mut bytes = [0; DROPPED_MAX];
                let len = Writer::dropped(&mut bytes, HEADER, self.unreported);
                Some(bytes[..len].to_vec())
            } else {
                None
            };
            let needed = record.len() + PREFIX + report.as_ref().map_or(0, |r| r.len() + PREFIX);
            if needed > self.capacity - self.used {
                self.unreported += 1;
                self.dropped += 1;
                return false;
            }
            if let Some(report) = report {
                self.used += report.len() + PREFIX;
                self.items.push_back(report);
                self.unreported = 0;
            }
            self.used += record.len() + PREFIX;
            self.items.push_back(record.to_vec());
            self.accepted += 1;
            true
        }

        fn pop(&mut self) -> Option<Vec<u8>> {
            if self.items.is_empty() && self.unreported > 0 {
                let mut bytes = [0; DROPPED_MAX];
                let len = Writer::dropped(&mut bytes, HEADER, self.unreported);
                self.items.push_back(bytes[..len].to_vec());
                self.used += len + PREFIX;
                self.unreported = 0;
            }
            let item = self.items.pop_front()?;
            self.used -= item.len() + PREFIX;
            self.removed += 1;
            Some(item)
        }
    }

    fn compare_with_model<const N: usize>(seed: u64) {
        let mut rng = Rng::new(seed);
        let mut queue = Queue::<N>::new();
        let mut model = Model {
            capacity: N,
            ..Model::default()
        };
        let bias = 1 + rng.below(8);
        for step in 0..4000u32 {
            if rng.below(10) < bias {
                let len = rng.below(N as u64 / 2) as usize;
                let record: Vec<u8> = (0..len).map(|i| step as u8 ^ i as u8).collect();
                assert_eq!(
                    queue.push(&record, HEADER),
                    model.push(&record),
                    "seed {seed} step {step}"
                );
            } else {
                assert_eq!(read(&mut queue), model.pop(), "seed {seed} step {step}");
            }
            let totals = queue.totals();
            assert_eq!(totals.accepted, model.accepted);
            assert_eq!(totals.dropped, model.dropped);
            assert_eq!(totals.removed, model.removed);
            assert!(queue.used <= N);
        }
        while let Some(expected) = model.pop() {
            assert_eq!(read(&mut queue).as_ref(), Some(&expected), "seed {seed}");
        }
        assert_eq!(read(&mut queue), None);
    }

    #[test]
    fn agrees_with_a_model_under_random_use() {
        for seed in 0..100 {
            compare_with_model::<64>(seed);
            compare_with_model::<97>(seed);
            compare_with_model::<512>(seed);
        }
    }

    #[test]
    fn what_goes_in_and_what_comes_out_add_up_under_random_use() {
        for seed in 0..50 {
            let mut rng = Rng::new(seed + 1000);
            let mut queue = Queue::<128>::new();
            let (mut sent, mut next_expected, mut reported) = (0u32, 0u32, 0u64);
            let mut out = [0u8; 128];
            for _ in 0..5000 {
                if rng.below(3) != 0 {
                    queue.push(&message(sent, rng.below(20) as usize), HEADER);
                    sent += 1;
                } else if let Some(len) = queue.peek(&mut out, HEADER) {
                    match decode(&out[..len]).unwrap().body {
                        Body::Text { message, .. } => {
                            let sequence: u32 = message[..8].parse().unwrap();
                            assert!(sequence >= next_expected, "seed {seed}: out of order");
                            next_expected = sequence + 1;
                        }
                        Body::Dropped { count } => {
                            reported += u64::from(count);
                            // Nothing else can have come out since the gap started.
                            next_expected += count;
                        }
                        Body::Dictionary { .. } => unreachable!(),
                    }
                    queue.commit();
                }
            }
            while let Some(len) = queue.peek(&mut out, HEADER) {
                if let Body::Dropped { count } = decode(&out[..len]).unwrap().body {
                    reported += u64::from(count);
                }
                queue.commit();
            }
            let totals = queue.totals();
            assert_eq!(totals.accepted + totals.dropped, u64::from(sent), "seed {seed}");
            assert_eq!(reported, totals.dropped, "seed {seed}");
        }
    }
}
