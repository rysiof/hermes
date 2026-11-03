//! A split virtqueue, from the driver's side.
//!
//! The rings are in memory a device can write to, so nothing that decides anything is kept there.
//! Which descriptors are free, how they're chained and how much of each chain a device may write
//! are all kept here instead, and the rings only get a copy. What comes back in the used ring is
//! then checked against that: a device can claim to have finished a chain, but only one it has,
//! and only having written as much as it was given.

use super::{SharedMemory, VirtioError};

const DESC_SIZE: usize = 16;
const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2;
const AVAIL_NO_INTERRUPT: u16 = 1;
const USED_NO_NOTIFY: u16 = 1;
/// The largest queue a split ring can have.
const MAX_SIZE: usize = 32768;

const AVAIL_RING: usize = 4;
const AVAIL_HEADER: usize = 4;
const USED_RING: usize = 4;
const USED_HEADER: usize = 4;
const USED_ELEM: usize = 8;
/// Each ring has a field for event suppression after it, which isn't used here, but is theirs.
const RING_TRAILER: usize = 2;

/// The most a cache line can be, on anything this runs on. What a device writes and what the CPU writes
/// can't share one, as on a non-coherent machine, one's write-back would overwrite the other. It costs a little memory
/// on the rest. Each piece of shared memory that the two take turns with is aligned to this.
pub const LINE: usize = 128;

/// How many bytes the rings of a queue of this size take, used ring included, from an offset
/// that's a multiple of 16.
pub const fn rings_size(size: usize) -> usize {
    (used_offset(size) + USED_HEADER + USED_ELEM * size + RING_TRAILER).next_multiple_of(LINE)
}

const fn avail_offset(size: usize) -> usize {
    DESC_SIZE * size
}

/// The available ring before it is aligned to only 2, and the specification only asks this for 4. The
/// device writes this one and the CPU that one, so it's on a line of its own: see [`LINE`]. That
/// counts as from the start of a queue, whose offset has to be a multiple of `LINE` for it to mean anything.
const fn used_offset(size: usize) -> usize {
    (avail_offset(size) + AVAIL_HEADER + 2 * size + RING_TRAILER).next_multiple_of(LINE)
}

/// Where a device finds a queue's rings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RingAddresses {
    pub desc: u64,
    pub avail: u64,
    pub used: u64,
}

/// A piece of a request, somewhere in the shared memory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Buffer {
    pub offset: usize,
    pub len: u32,
    /// True for what the device writes, and false for what it reads.
    pub device_writes: bool,
}

/// A request a device has finished, after checking.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Used {
    /// What `add` returned for it.
    pub head: u16,
    /// How many bytes the device says it wrote, which is no more than it was given.
    pub len: u32,
}

/// One queue. `N` is the most descriptors it can have, which is a power of two.
pub struct SplitQueue<const N: usize> {
    /// In the shared memory, and how many descriptors are really in use.
    offset: usize,
    size: u16,
    free_head: u16,
    free_count: u16,
    /// Only meaningful for descriptors in a chain or on the free list.
    next: [u16; N],
    in_flight: [bool; N],
    chain_len: [u16; N],
    writable: [u32; N],
    avail_idx: u16,
    last_used: u16,
    outstanding: u16,
    broken: bool,
}

impl<const N: usize> SplitQueue<N> {
    const CHECK: () = assert!(N.is_power_of_two() && N <= MAX_SIZE);

    /// A queue of the largest size both this and the device can do, whose rings go at `offset`.
    pub fn new(device_max: u16, offset: usize) -> Result<Self, VirtioError> {
        let () = Self::CHECK;
        // Split queues have to be a power of two, and a device could say anything.
        let limit = N.min(usize::from(device_max));
        if limit == 0 || !offset.is_multiple_of(DESC_SIZE) {
            return Err(VirtioError::Unsupported);
        }
        let size = 1usize << limit.ilog2();
        let mut next = [0; N];
        for (index, link) in next.iter_mut().enumerate().take(size) {
            *link = (index + 1) as u16;
        }
        Ok(Self {
            offset,
            size: size as u16,
            free_head: 0,
            free_count: size as u16,
            next,
            in_flight: [false; N],
            chain_len: [0; N],
            writable: [0; N],
            avail_idx: 0,
            last_used: 0,
            outstanding: 0,
            broken: false,
        })
    }

    /// Clears the rings, as whatever was using this memory last may have left its indexes there.
    pub fn init<M: SharedMemory>(&mut self, memory: &mut M) -> Result<(), VirtioError> {
        let size = usize::from(self.size);
        if self.offset + rings_size(size) > memory.size() {
            return Err(VirtioError::BadBuffer);
        }
        for at in (self.offset..self.offset + rings_size(size)).step_by(2) {
            memory.store16(at, 0);
        }
        // Most of what uses this polls, so an interrupt would only disturb whoever shares its line, until
        // `enable_interrupts` says otherwise.
        memory.store16(self.avail(), AVAIL_NO_INTERRUPT);
        memory.barrier();
        Ok(())
    }

    fn avail(&self) -> usize {
        self.offset + avail_offset(usize::from(self.size))
    }

    fn used(&self) -> usize {
        self.offset + used_offset(usize::from(self.size))
    }

    pub fn size(&self) -> u16 {
        self.size
    }

    /// Descriptors that aren't part of any request.
    pub fn free(&self) -> u16 {
        self.free_count
    }

    /// Requests the device has and hasn't finished.
    pub fn outstanding(&self) -> u16 {
        self.outstanding
    }

    /// Asks the device to interrupt when it's used a buffer, for a driver that waits for that rather
    /// than polling. `init` asks it not to.
    pub fn enable_interrupts<M: SharedMemory>(&mut self, memory: &mut M) {
        memory.store16(self.avail(), 0);
        memory.barrier();
    }

    /// Where a device finds this queue, given where the memory is.
    pub fn addresses<M: SharedMemory>(&self, memory: &M) -> RingAddresses {
        RingAddresses {
            desc: memory.base() + self.offset as u64,
            avail: memory.base() + self.avail() as u64,
            used: memory.base() + self.used() as u64,
        }
    }

    /// The head the next `add` will use, for a caller that picks a buffer by it.
    pub fn next_head(&self) -> Option<u16> {
        (self.free_count > 0).then_some(self.free_head)
    }

    /// Gives a device a request, returning the head that identifies it. The device isn't told
    /// until `should_notify` has been asked and the transport notified.
    pub fn add<M: SharedMemory>(&mut self, memory: &mut M, buffers: &[Buffer]) -> Result<u16, VirtioError> {
        if self.broken {
            return Err(VirtioError::Broken);
        }
        if buffers.is_empty() {
            return Err(VirtioError::BadBuffer);
        }
        if buffers.len() > usize::from(self.free_count) {
            return Err(VirtioError::Full);
        }
        let mut writable = 0u32;
        for buffer in buffers {
            let end = buffer.offset.checked_add(buffer.len as usize);
            if buffer.len == 0 || end.is_none_or(|end| end > memory.size()) {
                return Err(VirtioError::BadBuffer);
            }
            if buffer.device_writes {
                writable = writable.checked_add(buffer.len).ok_or(VirtioError::BadBuffer)?;
            }
        }
        let head = self.free_head;
        let mut index = head;
        for (position, buffer) in buffers.iter().enumerate() {
            let at = self.offset + DESC_SIZE * usize::from(index);
            let address = memory.base() + buffer.offset as u64;
            let link = self.next[usize::from(index)];
            let more = position + 1 < buffers.len();
            let flags = if more { DESC_NEXT } else { 0 } | if buffer.device_writes { DESC_WRITE } else { 0 };
            memory.store32(at, address as u32);
            memory.store32(at + 4, (address >> 32) as u32);
            memory.store32(at + 8, buffer.len);
            memory.store16(at + 12, flags);
            memory.store16(at + 14, if more { link } else { 0 });
            if more {
                index = link;
            }
        }
        // What's after the chain's end is the rest of the free list.
        self.free_head = self.next[usize::from(index)];
        self.free_count -= buffers.len() as u16;
        let slot = usize::from(head);
        self.in_flight[slot] = true;
        self.chain_len[slot] = buffers.len() as u16;
        self.writable[slot] = writable;
        self.outstanding += 1;

        let ring_slot = usize::from(self.avail_idx) & (usize::from(self.size) - 1);
        memory.store16(self.avail() + AVAIL_RING + 2 * ring_slot, head);
        // A device that sees the new index must also see everything it leads to.
        memory.barrier();
        self.avail_idx = self.avail_idx.wrapping_add(1);
        memory.store16(self.avail() + 2, self.avail_idx);
        // And this has to reach it before whatever notifies it, or before asking if it needs that.
        memory.barrier();
        Ok(head)
    }

    /// Whether the device wants telling about what was just added.
    pub fn should_notify<M: SharedMemory>(&self, memory: &M) -> bool {
        memory.load16(self.used()) & USED_NO_NOTIFY == 0
    }

    /// Takes the next request the device has finished, if there is one. A value that can't be right
    /// breaks the queue for good: whatever else the device has done to it can't be known by then.
    pub fn poll_used<M: SharedMemory>(&mut self, memory: &M) -> Result<Option<Used>, VirtioError> {
        if self.broken {
            return Err(VirtioError::Broken);
        }
        let finished = memory.load16(self.used() + 2).wrapping_sub(self.last_used);
        if finished == 0 {
            return Ok(None);
        }
        if finished > self.outstanding {
            return Err(self.break_queue());
        }
        // The index mustn't be seen before what it says is there.
        memory.barrier();
        let slot = usize::from(self.last_used) & (usize::from(self.size) - 1);
        let elem = self.used() + USED_RING + USED_ELEM * slot;
        let id = memory.load32(elem);
        let len = memory.load32(elem + 4);
        if id >= u32::from(self.size) {
            return Err(self.break_queue());
        }
        let head = id as usize;
        if !self.in_flight[head] || len > self.writable[head] {
            return Err(self.break_queue());
        }
        self.release(id as u16);
        self.last_used = self.last_used.wrapping_add(1);
        self.outstanding -= 1;
        Ok(Some(Used { head: id as u16, len }))
    }

    /// Stops the queue from doing anything more, as a caller does when it gives up on a device.
    pub fn break_queue(&mut self) -> VirtioError {
        self.broken = true;
        VirtioError::Corrupt
    }

    /// Puts a finished chain on the free list, by the links kept here and not those in the rings.
    fn release(&mut self, head: u16) {
        let slot = usize::from(head);
        self.in_flight[slot] = false;
        let mut last = head;
        for _ in 1..self.chain_len[slot] {
            last = self.next[usize::from(last)];
        }
        self.next[usize::from(last)] = self.free_head;
        self.free_head = head;
        self.free_count += self.chain_len[slot];
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::{DeviceQueue, PlainMemory};
    use super::*;
    use crate::testutil::Rng;
    use std::collections::{BTreeMap, BTreeSet};
    use std::vec::Vec;

    const BASE: u64 = 0x8000_0000;

    fn setup<const N: usize>(device_max: u16) -> (SplitQueue<N>, PlainMemory, DeviceQueue) {
        let mut memory = PlainMemory::new(BASE, 0x20000);
        let mut queue = SplitQueue::<N>::new(device_max, 0).unwrap();
        queue.init(&mut memory).unwrap();
        let device = DeviceQueue::new(queue.addresses(&memory), queue.size(), BASE);
        (queue, memory, device)
    }

    fn read_buffer(offset: usize, len: u32) -> Buffer {
        Buffer {
            offset,
            len,
            device_writes: false,
        }
    }

    fn write_buffer(offset: usize, len: u32) -> Buffer {
        Buffer {
            offset,
            len,
            device_writes: true,
        }
    }

    #[test]
    fn size_is_the_largest_power_of_two_both_can_do() {
        for (device_max, expected) in [(1, 1), (2, 2), (3, 2), (7, 4), (8, 8), (9, 8), (1024, 8), (u16::MAX, 8)] {
            assert_eq!(
                SplitQueue::<8>::new(device_max, 0).unwrap().size(),
                expected,
                "{device_max}"
            );
        }
        assert!(SplitQueue::<8>::new(0, 0).is_err());
    }

    #[test]
    fn rings_are_aligned_as_the_specification_says() {
        for size in [1usize, 2, 3, 4, 8, 64, 256, 1024] {
            assert_eq!(avail_offset(size) % 16, 0, "{size}");
            assert_eq!(used_offset(size) % 4, 0, "{size}");
            // Nothing overlaps: the available ring with its trailer ends before the used ring.
            assert!(avail_offset(size) + 6 + 2 * size <= used_offset(size), "{size}");
        }
        assert!(SplitQueue::<8>::new(8, 8).is_err());
    }

    #[test]
    fn what_a_device_writes_does_not_share_a_line_with_what_the_cpu_writes() {
        for size in [1usize, 2, 3, 4, 8, 64, 256, 1024] {
            assert_eq!(used_offset(size) % LINE, 0, "{size}");
            assert_eq!(rings_size(size) % LINE, 0, "{size}");
        }
    }

    #[test]
    fn addresses_include_the_base_and_offset() {
        let memory = PlainMemory::new(0x1234_0000_0000, 0x4000);
        let queue = SplitQueue::<8>::new(8, 0x100).unwrap();
        let rings = queue.addresses(&memory);
        assert_eq!(rings.desc, 0x1234_0000_0100);
        assert_eq!(rings.avail, 0x1234_0000_0100 + 16 * 8);
        assert_eq!(rings.used, 0x1234_0000_0100 + used_offset(8) as u64);
    }

    #[test]
    fn a_chain_reaches_the_device_as_it_was_given() {
        let (mut queue, mut memory, mut device) = setup::<8>(8);
        let head = queue
            .add(
                &mut memory,
                &[
                    read_buffer(0x1000, 16),
                    write_buffer(0x2000, 512),
                    write_buffer(0x3000, 1),
                ],
            )
            .unwrap();
        assert_eq!(head, 0);
        let chain = device.pop(memory.bytes()).unwrap();
        assert_eq!(chain.head, head);
        assert_eq!(
            chain.segments,
            [
                (BASE + 0x1000, 16, false),
                (BASE + 0x2000, 512, true),
                (BASE + 0x3000, 1, true)
            ]
        );
        assert!(device.pop(memory.bytes()).is_none());
    }

    #[test]
    fn polling_asks_the_device_not_to_interrupt() {
        let (_queue, memory, device) = setup::<8>(8);
        assert_eq!(
            device.avail_flags(memory.bytes()) & AVAIL_NO_INTERRUPT,
            AVAIL_NO_INTERRUPT
        );
    }

    #[test]
    fn notifying_follows_what_the_device_asks() {
        let (mut queue, mut memory, device) = setup::<8>(8);
        queue.add(&mut memory, &[read_buffer(0, 4)]).unwrap();
        assert!(queue.should_notify(&memory));
        device.set_used_flags(memory.bytes_mut(), USED_NO_NOTIFY);
        assert!(!queue.should_notify(&memory));
    }

    #[test]
    fn index_is_published_only_after_a_barrier() {
        let (mut queue, mut memory, device) = setup::<8>(8);
        memory.watch_avail_idx(device.avail_idx_offset());
        queue
            .add(&mut memory, &[read_buffer(0, 4), write_buffer(4, 4)])
            .unwrap();
        assert_eq!(memory.published_without_barrier(), 0);
        assert_eq!(memory.idx_stores(), 1);
        // And then there's another, for the notification that comes after.
        assert!(!memory.unfenced_writes());
    }

    #[test]
    fn used_elements_are_read_only_after_a_barrier() {
        let (mut queue, mut memory, mut device) = setup::<8>(8);
        let head = queue.add(&mut memory, &[write_buffer(0, 4)]).unwrap();
        device.pop(memory.bytes()).unwrap();
        device.push(memory.bytes_mut(), head.into(), 4);
        memory.watch_used(device.used_idx_offset(), device.used_ring_offset());
        assert_eq!(queue.poll_used(&memory).unwrap(), Some(Used { head, len: 4 }));
        assert_eq!(memory.read_without_barrier(), 0);
        assert!(memory.saw_used_read());
    }

    #[test]
    fn nothing_finished_means_nothing_to_take() {
        let (mut queue, mut memory, mut device) = setup::<8>(8);
        assert_eq!(queue.poll_used(&memory).unwrap(), None);
        queue.add(&mut memory, &[write_buffer(0, 4)]).unwrap();
        device.pop(memory.bytes()).unwrap();
        assert_eq!(queue.poll_used(&memory).unwrap(), None);
    }

    #[test]
    fn running_out_of_descriptors_is_reported_and_undone_by_finishing() {
        let (mut queue, mut memory, mut device) = setup::<4>(4);
        let first = queue
            .add(
                &mut memory,
                &[write_buffer(0, 1), write_buffer(1, 1), write_buffer(2, 1)],
            )
            .unwrap();
        assert_eq!(queue.free(), 1);
        assert_eq!(
            queue.add(&mut memory, &[read_buffer(0, 1), read_buffer(1, 1)]),
            Err(VirtioError::Full)
        );
        assert_eq!(queue.free(), 1);
        device.pop(memory.bytes()).unwrap();
        device.push(memory.bytes_mut(), first.into(), 3);
        queue.poll_used(&memory).unwrap().unwrap();
        assert_eq!(queue.free(), 4);
        queue
            .add(
                &mut memory,
                &[
                    read_buffer(0, 1),
                    read_buffer(1, 1),
                    read_buffer(2, 1),
                    read_buffer(3, 1),
                ],
            )
            .unwrap();
        assert_eq!(queue.free(), 0);
    }

    #[test]
    fn indexes_carry_on_past_wrapping() {
        let (mut queue, mut memory, mut device) = setup::<2>(2);
        for round in 0..70_000u32 {
            let head = queue.add(&mut memory, &[write_buffer(0, 8)]).unwrap();
            let chain = device.pop(memory.bytes()).unwrap();
            assert_eq!(chain.head, head);
            device.push(memory.bytes_mut(), head.into(), round % 9);
            assert_eq!(queue.poll_used(&memory).unwrap(), Some(Used { head, len: round % 9 }));
        }
    }

    #[test]
    fn buffers_that_cant_be_given_are_refused_with_nothing_changed() {
        let (mut queue, mut memory, _) = setup::<8>(8);
        let size = memory.size();
        for buffers in [
            &[][..],
            &[read_buffer(0, 0)],
            &[read_buffer(size, 1)],
            &[read_buffer(size - 1, 2)],
            &[read_buffer(0, 4), read_buffer(usize::MAX, 4)],
            &[write_buffer(0, u32::MAX), write_buffer(0, u32::MAX)],
        ] {
            assert_eq!(
                queue.add(&mut memory, buffers),
                Err(VirtioError::BadBuffer),
                "{buffers:?}"
            );
        }
        assert_eq!(queue.free(), 8);
    }

    /// One request and one claim about it, for each of the ways the claim can be wrong.
    fn claim(id: u32, len: u32) -> Result<Option<Used>, VirtioError> {
        let (mut queue, mut memory, mut device) = setup::<8>(8);
        let head = queue
            .add(&mut memory, &[read_buffer(0, 16), write_buffer(16, 32)])
            .unwrap();
        device.pop(memory.bytes()).unwrap();
        device.push(memory.bytes_mut(), id, len);
        let result = queue.poll_used(&memory);
        assert_eq!(result.is_ok(), id == u32::from(head) && len <= 32);
        result
    }

    #[test]
    fn an_id_past_the_end_is_refused() {
        for id in [8, 9, 1000, u32::MAX, u32::from(u16::MAX), 1 << 16] {
            assert_eq!(claim(id, 0), Err(VirtioError::Corrupt), "{id}");
        }
    }

    #[test]
    fn an_id_not_in_flight_is_refused() {
        // Descriptor 1 is the chain's middle, which is no head, and 2 was never handed over.
        assert_eq!(claim(1, 0), Err(VirtioError::Corrupt));
        assert_eq!(claim(2, 0), Err(VirtioError::Corrupt));
    }

    #[test]
    fn a_length_longer_than_what_could_be_written_is_refused() {
        assert_eq!(claim(0, 33), Err(VirtioError::Corrupt));
        assert_eq!(claim(0, u32::MAX), Err(VirtioError::Corrupt));
        assert_eq!(claim(0, 32), Ok(Some(Used { head: 0, len: 32 })));
    }

    #[test]
    fn nothing_writable_means_no_length_at_all() {
        let (mut queue, mut memory, mut device) = setup::<8>(8);
        let head = queue.add(&mut memory, &[read_buffer(0, 16)]).unwrap();
        device.pop(memory.bytes()).unwrap();
        device.push(memory.bytes_mut(), head.into(), 1);
        assert_eq!(queue.poll_used(&memory), Err(VirtioError::Corrupt));
    }

    #[test]
    fn the_same_chain_finished_twice_is_refused() {
        let (mut queue, mut memory, mut device) = setup::<8>(8);
        let head = queue.add(&mut memory, &[write_buffer(0, 16)]).unwrap();
        queue.add(&mut memory, &[write_buffer(0, 16)]).unwrap();
        device.pop(memory.bytes()).unwrap();
        device.push(memory.bytes_mut(), head.into(), 16);
        device.push(memory.bytes_mut(), head.into(), 16);
        assert!(queue.poll_used(&memory).unwrap().is_some());
        let free = queue.free();
        assert_eq!(queue.poll_used(&memory), Err(VirtioError::Corrupt));
        assert_eq!(queue.free(), free);
    }

    #[test]
    fn an_index_that_claims_too_much_is_refused() {
        for jump in [2, 3, 8, 9, 0x8000, 0xffff] {
            let (mut queue, mut memory, device) = setup::<8>(8);
            queue.add(&mut memory, &[write_buffer(0, 16)]).unwrap();
            device.set_used_idx(memory.bytes_mut(), jump);
            assert_eq!(queue.poll_used(&memory), Err(VirtioError::Corrupt), "{jump}");
        }
    }

    #[test]
    fn a_broken_queue_stays_broken() {
        let (mut queue, mut memory, device) = setup::<8>(8);
        queue.add(&mut memory, &[write_buffer(0, 16)]).unwrap();
        device.set_used_idx(memory.bytes_mut(), 5);
        assert_eq!(queue.poll_used(&memory), Err(VirtioError::Corrupt));
        device.set_used_idx(memory.bytes_mut(), 0);
        assert_eq!(queue.poll_used(&memory), Err(VirtioError::Broken));
        assert_eq!(queue.add(&mut memory, &[read_buffer(0, 1)]), Err(VirtioError::Broken));
    }

    #[test]
    fn links_in_the_rings_decide_nothing() {
        let (mut queue, mut memory, mut device) = setup::<4>(4);
        let head = queue
            .add(
                &mut memory,
                &[write_buffer(0, 1), write_buffer(1, 1), write_buffer(2, 1)],
            )
            .unwrap();
        let free = queue.free();
        // A device writing over the whole table can't change what gets freed.
        for at in 0..16 * 4 {
            memory.bytes_mut()[at] = 0xff;
        }
        device.push(memory.bytes_mut(), head.into(), 0);
        queue.poll_used(&memory).unwrap().unwrap();
        assert_eq!(queue.free(), free + 3);
        let all: Vec<_> = (0..4)
            .map(|i| queue.add(&mut memory, &[read_buffer(i, 1)]).unwrap())
            .collect();
        assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), 4);
    }

    #[test]
    fn stale_rings_from_earlier_use_are_cleared() {
        let mut memory = PlainMemory::new(BASE, 0x1000);
        memory.bytes_mut().fill(0xaa);
        let mut queue = SplitQueue::<8>::new(8, 0).unwrap();
        queue.init(&mut memory).unwrap();
        assert_eq!(queue.poll_used(&memory), Ok(None));
        let mut device = DeviceQueue::new(queue.addresses(&memory), 8, BASE);
        assert!(device.pop(memory.bytes()).is_none());
    }

    /// What the queue says, against a plain list of what ought to be in flight.
    fn compare_with_model<const N: usize>(seed: u64, device_max: u16) {
        let mut rng = Rng::new(seed);
        let (mut queue, mut memory, mut device) = setup::<N>(device_max);
        let size = queue.size();
        // Head to what was added, then what the device has taken, in the order it took them.
        let mut added: BTreeMap<u16, Vec<(u64, u32, bool)>> = BTreeMap::new();
        let mut taken: Vec<(u16, u32)> = Vec::new();
        let mut unseen: Vec<u16> = Vec::new();
        let mut finished: Vec<(u16, u32)> = Vec::new();
        let mut free = size;

        for _ in 0..4000 {
            match rng.below(4) {
                0 => {
                    let count = rng.below(5) as usize + 1;
                    let buffers: Vec<Buffer> = (0..count)
                        .map(|_| Buffer {
                            offset: rng.below(0x1000) as usize,
                            len: rng.below(0x1000) as u32 + 1,
                            device_writes: rng.below(2) == 0,
                        })
                        .collect();
                    match queue.add(&mut memory, &buffers) {
                        Ok(head) => {
                            assert!(count <= usize::from(free));
                            assert!(!added.contains_key(&head), "a head still in use came back");
                            free -= count as u16;
                            unseen.push(head);
                            let segments = buffers
                                .iter()
                                .map(|b| (BASE + b.offset as u64, b.len, b.device_writes))
                                .collect();
                            added.insert(head, segments);
                        }
                        Err(VirtioError::Full) => assert!(count > usize::from(free)),
                        Err(other) => panic!("{other:?}"),
                    }
                }
                1 => match device.pop(memory.bytes()) {
                    Some(chain) => {
                        assert_eq!(chain.head, unseen.remove(0));
                        assert_eq!(chain.segments, added[&chain.head]);
                        let writable: u32 = chain.segments.iter().filter(|s| s.2).map(|s| s.1).sum();
                        taken.push((chain.head, rng.below(u64::from(writable) + 1) as u32));
                    }
                    None => assert!(unseen.is_empty()),
                },
                2 if !taken.is_empty() => {
                    // A device may finish things in any order.
                    let (head, len) = taken.remove(rng.below(taken.len() as u64) as usize);
                    device.push(memory.bytes_mut(), head.into(), len);
                    finished.push((head, len));
                }
                _ => match queue.poll_used(&memory).unwrap() {
                    Some(used) => {
                        let (head, len) = finished.remove(0);
                        assert_eq!(used, Used { head, len });
                        free += added.remove(&head).unwrap().len() as u16;
                    }
                    None => assert!(finished.is_empty()),
                },
            }
            assert_eq!(queue.free(), free);
        }
    }

    #[test]
    fn randomized_against_a_model() {
        for seed in 1..=30 {
            compare_with_model::<2>(seed, 2);
            compare_with_model::<8>(seed, 8);
            compare_with_model::<8>(seed, 5);
            compare_with_model::<256>(seed, 256);
        }
    }

    /// Whatever arrives in the used ring, the queue never gives out a descriptor twice, nor reports
    /// anything but a real request, nor panics. A broken queue is the only other acceptable result.
    fn survive_garbage<const N: usize>(seed: u64) {
        let mut rng = Rng::new(seed);
        let (mut queue, mut memory, mut device) = setup::<N>(u16::try_from(N).unwrap());
        let size = usize::from(queue.size());
        let mut in_flight: BTreeMap<u16, (u32, u16)> = BTreeMap::new();
        let used_start = used_offset(size);
        for _ in 0..500 {
            let count = rng.below(3) as usize + 1;
            let buffers: Vec<Buffer> = (0..count).map(|i| write_buffer(i, 8)).collect();
            match queue.add(&mut memory, &buffers) {
                Ok(head) => {
                    assert!(in_flight.insert(head, (8 * count as u32, count as u16)).is_none());
                    let _ = device.pop(memory.bytes());
                }
                Err(VirtioError::Full) => {}
                Err(VirtioError::Broken) => return,
                Err(other) => panic!("{other:?}"),
            }
            // Sometimes the truth, sometimes small lies, sometimes noise over the whole ring.
            match rng.below(4) {
                0 => {
                    if let Some((&head, &(writable, _))) = in_flight.iter().next() {
                        device.push(
                            memory.bytes_mut(),
                            head.into(),
                            rng.below(u64::from(writable) + 1) as u32,
                        );
                    }
                }
                1 => device.push(
                    memory.bytes_mut(),
                    rng.below(2 * size as u64) as u32,
                    rng.below(32) as u32,
                ),
                2 => {
                    for _ in 0..4 {
                        let at = used_start + rng.below((USED_HEADER + USED_ELEM * size) as u64) as usize;
                        memory.bytes_mut()[at] = rng.next() as u8;
                    }
                }
                _ => {}
            }
            let free_before = queue.free();
            match queue.poll_used(&memory) {
                Ok(None) => assert_eq!(queue.free(), free_before),
                Ok(Some(used)) => {
                    let (writable, chain) = in_flight.remove(&used.head).expect("a request nobody made");
                    assert!(used.len <= writable);
                    assert_eq!(queue.free(), free_before + chain);
                }
                Err(VirtioError::Corrupt) => {
                    assert_eq!(queue.free(), free_before);
                    return;
                }
                Err(other) => panic!("{other:?}"),
            }
            let accounted: u16 = in_flight.values().map(|v| v.1).sum();
            assert_eq!(usize::from(queue.free() + accounted), size);
        }
    }

    #[test]
    fn garbage_in_the_used_ring_is_survived() {
        for seed in 1..=300 {
            survive_garbage::<2>(seed);
            survive_garbage::<8>(seed);
            survive_garbage::<64>(seed);
        }
    }
}
