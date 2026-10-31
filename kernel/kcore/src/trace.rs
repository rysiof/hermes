//! A ring of binary records of what the kernel did, as cheap as it can be to add one, and for a tool
//! or a test to read. It has none of Zephyr's `subsys/tracing` backends or its CTF. The newest push out
//! the oldest, as what led up to now is what's wanted, and it counts how many are lost.

/// What happened. Numbers in here are part of the format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// The CPU went from this thread to that, or from boot if there was none.
    ThreadSwitch { from: Option<u16>, to: u16 },
    /// An interrupt handler is about to start on this line.
    IrqEnter { line: u32 },
    /// That's finished.
    IrqExit { line: u32 },
    /// Something the application said: an identifier of its own, and a value.
    User { id: u16, value: u32 },
}

const KIND_SWITCH: u8 = 1;
const KIND_IRQ_ENTER: u8 = 2;
const KIND_IRQ_EXIT: u8 = 3;
const KIND_USER: u8 = 4;
const NO_THREAD: u16 = u16::MAX;

/// A moment and what happened in it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Record {
    /// A low 32 bits of `timing::counter`, so it's only good for differences.
    pub time: u32,
    pub event: Event,
}

impl Record {
    /// How big a record is on the way out.
    pub const SIZE: usize = 12;

    /// Little-endian: time (u32), kind (u8), zero (u8), first (u16), second (u32).
    pub const fn to_bytes(&self) -> [u8; Self::SIZE] {
        let (kind, first, second) = match self.event {
            Event::ThreadSwitch { from, to } => {
                let from = match from {
                    Some(from) => from,
                    None => NO_THREAD,
                };
                (KIND_SWITCH, from, to as u32)
            }
            Event::IrqEnter { line } => (KIND_IRQ_ENTER, 0, line),
            Event::IrqExit { line } => (KIND_IRQ_EXIT, 0, line),
            Event::User { id, value } => (KIND_USER, id, value),
        };
        let time = self.time.to_le_bytes();
        let first = first.to_le_bytes();
        let second = second.to_le_bytes();
        [
            time[0], time[1], time[2], time[3], kind, 0, first[0], first[1], second[0], second[1], second[2],
            second[3],
        ]
    }

    /// Reads one back, if it's one of these.
    pub const fn from_bytes(bytes: &[u8; Self::SIZE]) -> Option<Self> {
        let time = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let first = u16::from_le_bytes([bytes[6], bytes[7]]);
        let second = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let event = match bytes[4] {
            KIND_SWITCH => Event::ThreadSwitch {
                from: if first == NO_THREAD { None } else { Some(first) },
                to: second as u16,
            },
            KIND_IRQ_ENTER => Event::IrqEnter { line: second },
            KIND_IRQ_EXIT => Event::IrqExit { line: second },
            KIND_USER => Event::User {
                id: first,
                value: second,
            },
            _ => return None,
        };
        Some(Self { time, event })
    }
}

/// The last `N` records.
#[derive(Clone, Copy, Debug)]
pub struct TraceRing<const N: usize> {
    records: [Record; N],
    head: usize,
    len: usize,
    lost: u32,
}

impl<const N: usize> TraceRing<N> {
    pub const fn new() -> Self {
        Self {
            records: [Record {
                time: 0,
                event: Event::User { id: 0, value: 0 },
            }; N],
            head: 0,
            len: 0,
            lost: 0,
        }
    }

    pub fn push(&mut self, record: Record) {
        let at = (self.head + self.len) % N;
        self.records[at] = record;
        if self.len == N {
            self.head = (self.head + 1) % N;
            self.lost = self.lost.saturating_add(1);
        } else {
            self.len += 1;
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many have been pushed out unread since this was last cleared.
    pub const fn lost(&self) -> u32 {
        self.lost
    }

    /// Takes out the oldest record.
    pub fn pop(&mut self) -> Option<Record> {
        if self.is_empty() {
            return None;
        }
        let record = self.records[self.head];
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(record)
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.lost = 0;
    }
}

impl<const N: usize> Default for TraceRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::VecDeque;

    fn user(value: u32) -> Record {
        Record {
            time: value,
            event: Event::User { id: 7, value },
        }
    }

    #[test]
    fn newest_push_out_oldest_and_are_counted() {
        let mut ring = TraceRing::<3>::new();
        for value in 0..5 {
            ring.push(user(value));
        }
        assert_eq!(ring.lost(), 2);
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.pop(), Some(user(2)));
        assert_eq!(ring.pop(), Some(user(3)));
        assert_eq!(ring.pop(), Some(user(4)));
        assert_eq!(ring.pop(), None);
        ring.clear();
        assert_eq!(ring.lost(), 0);
    }

    #[test]
    fn records_have_a_known_form() {
        let record = Record {
            time: 0x0403_0201,
            event: Event::ThreadSwitch {
                from: Some(0x0605),
                to: 0x0807,
            },
        };
        assert_eq!(
            record.to_bytes(),
            [1, 2, 3, 4, KIND_SWITCH, 0, 5, 6, 7, 8, 0, 0]
        );
        let record = Record {
            time: 1,
            event: Event::ThreadSwitch { from: None, to: 2 },
        };
        assert_eq!(record.to_bytes()[6..8], [0xff, 0xff]);
        let record = Record {
            time: 0,
            event: Event::IrqEnter { line: 0x0102_0304 },
        };
        assert_eq!(record.to_bytes()[4..], [KIND_IRQ_ENTER, 0, 0, 0, 4, 3, 2, 1]);
    }

    #[test]
    fn each_kind_comes_back_as_it_went() {
        let mut rng = Rng::new(1);
        for _ in 0..2000 {
            let (a, b) = (rng.next() as u32, rng.next() as u16);
            let from = (b != NO_THREAD).then_some(b);
            let event = match rng.below(4) {
                0 => Event::ThreadSwitch { from, to: a as u16 },
                1 => Event::IrqEnter { line: a },
                2 => Event::IrqExit { line: a },
                _ => Event::User { id: b, value: a },
            };
            let record = Record { time: a, event };
            assert_eq!(Record::from_bytes(&record.to_bytes()), Some(record));
        }
        assert_eq!(Record::from_bytes(&[0; Record::SIZE]), None);
    }

    #[test]
    fn matches_a_deque_under_random_operations() {
        let mut rng = Rng::new(2);
        let mut ring = TraceRing::<5>::new();
        let mut model = VecDeque::new();
        let mut lost = 0;
        for value in 0..5000 {
            if rng.below(3) != 0 {
                ring.push(user(value));
                model.push_back(user(value));
                if model.len() > 5 {
                    model.pop_front();
                    lost += 1;
                }
            } else {
                assert_eq!(ring.pop(), model.pop_front());
            }
            assert_eq!(ring.len(), model.len());
            assert_eq!(ring.lost(), lost);
        }
    }
}
