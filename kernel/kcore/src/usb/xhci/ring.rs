//! The rings, section 4.9: a producer ring that software fills and the controller reads, ending in a link
//! TRB back to its start, and the event ring the controller fills. Whose a TRB is is its cycle bit against
//! the cycle state of whoever's reading, which flips each time round.

use super::trb::{self, Trb};
use crate::virtio::SharedMemory;

/// A command or transfer ring of `size` TRBs in one segment, the last of which is the link.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ProducerRing {
    /// Where it starts in the shared memory.
    offset: usize,
    size: usize,
    enqueue: usize,
    cycle: bool,
}

impl ProducerRing {
    pub fn new<M: SharedMemory>(memory: &mut M, offset: usize, size: usize) -> Self {
        assert!(size >= 2 && offset.is_multiple_of(64));
        for index in 0..size {
            write(memory, offset + index * trb::SIZE, Trb::default());
        }
        Self {
            offset,
            size,
            enqueue: 0,
            cycle: true,
        }
    }

    /// The controller's address of the next TRB, with the cycle state it'll be written in: what a
    /// Set TR Dequeue Pointer or Address Device says.
    pub fn dequeue_pointer<M: SharedMemory>(&self, memory: &M) -> u64 {
        self.address(memory, self.enqueue) | u64::from(self.cycle)
    }

    pub fn address<M: SharedMemory>(&self, memory: &M, index: usize) -> u64 {
        memory.base() + (self.offset + index * trb::SIZE) as u64
    }

    pub fn start<M: SharedMemory>(&self, memory: &M) -> u64 {
        self.address(memory, 0)
    }

    /// Puts a TRB on the ring with the producer's cycle, and says where. At the end, the link TRB is given
    /// to the controller too, chained if what's before it is, so that a TD can go round the end.
    pub fn push<M: SharedMemory>(&mut self, memory: &mut M, entry: Trb) -> u64 {
        let at = self.address(memory, self.enqueue);
        let cycle = if self.cycle { trb::CYCLE } else { 0 };
        write(
            memory,
            self.offset + self.enqueue * trb::SIZE,
            Trb {
                control: entry.control & !trb::CYCLE | cycle,
                ..entry
            },
        );
        self.enqueue += 1;
        if self.enqueue == self.size - 1 {
            let link = Trb::new(
                trb::LINK,
                self.start(memory),
                0,
                trb::TOGGLE_CYCLE | entry.control & trb::CHAIN | cycle,
            );
            write(memory, self.offset + self.enqueue * trb::SIZE, link);
            self.enqueue = 0;
            self.cycle = !self.cycle;
        }
        at
    }
}

/// Writes a TRB with its control word last, after a barrier, as that's where its cycle bit is.
fn write<M: SharedMemory>(memory: &mut M, offset: usize, entry: Trb) {
    let words = entry.words();
    for (index, word) in words[..3].iter().enumerate() {
        memory.store32(offset + 4 * index, *word);
    }
    memory.barrier();
    memory.store32(offset + 12, words[3]);
}

/// The event ring's one segment, and where the next event will be.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct EventRing {
    offset: usize,
    size: usize,
    dequeue: usize,
    cycle: bool,
}

impl EventRing {
    pub fn new<M: SharedMemory>(memory: &mut M, offset: usize, size: usize) -> Self {
        for index in 0..size {
            write(memory, offset + index * trb::SIZE, Trb::default());
        }
        Self {
            offset,
            size,
            dequeue: 0,
            cycle: true,
        }
    }

    pub const fn size(&self) -> usize {
        self.size
    }

    pub fn start<M: SharedMemory>(&self, memory: &M) -> u64 {
        memory.base() + self.offset as u64
    }

    /// What ERDP is to say: the next event to look at.
    pub fn dequeue_pointer<M: SharedMemory>(&self, memory: &M) -> u64 {
        memory.base() + (self.offset + self.dequeue * trb::SIZE) as u64
    }

    /// The next event if the controller's written it, which it has if its cycle bit is ours.
    pub fn next<M: SharedMemory>(&mut self, memory: &M) -> Option<Trb> {
        let offset = self.offset + self.dequeue * trb::SIZE;
        let control = memory.load32(offset + 12);
        if (control & trb::CYCLE != 0) != self.cycle {
            return None;
        }
        // The rest of it was written before the control word.
        memory.barrier();
        let entry = Trb::from_words([
            memory.load32(offset),
            memory.load32(offset + 4),
            memory.load32(offset + 8),
            control,
        ]);
        self.dequeue += 1;
        if self.dequeue == self.size {
            self.dequeue = 0;
            self.cycle = !self.cycle;
        }
        Some(entry)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// Memory on the host, at an address a controller might have.
    pub struct Ram {
        pub bytes: Vec<u8>,
        pub base: u64,
    }

    impl Ram {
        pub fn new(size: usize) -> Self {
            Self {
                bytes: vec![0; size],
                base: 0x8000_0000,
            }
        }

        pub fn trb(&self, offset: usize) -> Trb {
            Trb::from_words([0, 4, 8, 12].map(|at| self.load32(offset + at)))
        }

        pub fn put_trb(&mut self, offset: usize, entry: Trb) {
            write(self, offset, entry);
        }
    }

    impl SharedMemory for Ram {
        fn base(&self) -> u64 {
            self.base
        }
        fn size(&self) -> usize {
            self.bytes.len()
        }
        fn load16(&self, offset: usize) -> u16 {
            u16::from_le_bytes([self.bytes[offset], self.bytes[offset + 1]])
        }
        fn load32(&self, offset: usize) -> u32 {
            u32::from_le_bytes(self.bytes[offset..offset + 4].try_into().unwrap())
        }
        fn store16(&mut self, offset: usize, value: u16) {
            self.bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        fn store32(&mut self, offset: usize, value: u32) {
            self.bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn read(&self, offset: usize, out: &mut [u8]) {
            out.copy_from_slice(&self.bytes[offset..offset + out.len()]);
        }
        fn write(&mut self, offset: usize, data: &[u8]) {
            self.bytes[offset..offset + data.len()].copy_from_slice(data);
        }
        fn barrier(&self) {}
    }

    /// A controller's side of a producer ring: follows links, and stops at a TRB that isn't its own.
    struct Consumer {
        offset: usize,
        index: usize,
        cycle: bool,
    }

    impl Consumer {
        fn next(&mut self, ram: &Ram) -> Option<Trb> {
            loop {
                let entry = ram.trb(self.offset + self.index * trb::SIZE);
                if entry.cycle() != self.cycle {
                    return None;
                }
                if entry.kind() == trb::LINK {
                    self.index = ((entry.parameter - ram.base) as usize - self.offset) / trb::SIZE;
                    if entry.control & trb::TOGGLE_CYCLE != 0 {
                        self.cycle = !self.cycle;
                    }
                    continue;
                }
                self.index += 1;
                return Some(entry);
            }
        }
    }

    #[test]
    fn a_producer_ring_goes_round_many_times_with_nothing_seen_twice() {
        let mut ram = Ram::new(4096);
        let mut ring = ProducerRing::new(&mut ram, 256, 8);
        let mut consumer = Consumer {
            offset: 256,
            index: 0,
            cycle: true,
        };
        for round in 0..50u64 {
            let at = ring.push(&mut ram, Trb::new(trb::NORMAL, round, 0, 0));
            assert!(at >= ram.base + 256 && at < ram.base + 256 + 7 * 16);
            let seen = consumer.next(&ram).unwrap();
            assert_eq!(seen.parameter, round);
            // Nothing more is the controller's until it's given.
            assert_eq!(consumer.next(&ram), None);
        }
    }

    #[test]
    fn a_td_round_the_end_is_chained_through_the_link() {
        let mut ram = Ram::new(4096);
        let mut ring = ProducerRing::new(&mut ram, 0, 4);
        ring.push(&mut ram, Trb::new(trb::NORMAL, 0, 0, 0));
        ring.push(&mut ram, Trb::new(trb::NORMAL, 1, 0, 0));
        ring.push(&mut ram, Trb::new(trb::NORMAL, 2, 0, trb::CHAIN));
        let link = ram.trb(3 * 16);
        assert_eq!(link.kind(), trb::LINK);
        assert!(link.control & trb::CHAIN != 0 && link.control & trb::TOGGLE_CYCLE != 0);
        assert!(link.cycle());
        assert_eq!(link.parameter, ram.base);
        // The second time round, TRBs are written with the cycle bit clear.
        ring.push(&mut ram, Trb::new(trb::NORMAL, 3, 0, trb::CYCLE));
        assert!(!ram.trb(0).cycle());
        assert_eq!(ring.dequeue_pointer(&ram), ram.base + 16);
    }

    #[test]
    fn events_are_taken_by_their_cycle_bit_and_the_ring_wraps() {
        let mut ram = Ram::new(4096);
        let mut events = EventRing::new(&mut ram, 1024, 4);
        assert_eq!(events.next(&ram), None);
        let mut producer_cycle = true;
        let mut at = 0;
        for event in 0..20u64 {
            let flags = if producer_cycle { trb::CYCLE } else { 0 };
            ram.put_trb(1024 + at * 16, Trb::new(trb::TRANSFER_EVENT, event, 0, flags));
            at += 1;
            if at == 4 {
                at = 0;
                producer_cycle = !producer_cycle;
            }
            assert_eq!(events.next(&ram).unwrap().parameter, event);
            // The one after is last time round's, until it's written again.
            assert_eq!(events.next(&ram), None);
            assert_eq!(events.dequeue_pointer(&ram), ram.base + 1024 + at as u64 * 16);
        }
    }
}
