//! A general-purpose memory allocator with bounded time per operation.
//!
//! Memory is carved into chunks of [`UNIT`]-byte units. Each chunk starts with a one-unit
//! header holding its own size, its left neighbour's size and whether it's in use, which
//! is what lets a free merge with both neighbours in constant time. Free chunks sit on one
//! list per power-of-two size class, linked through their first payload unit. Allocation
//! takes the first chunk from the smallest class that must fit, so it looks at no more
//! lists than there are classes, and doesn't search within a list.
//!
//! All of this is safe code over [`Words`]. The kernel implements that with bounds-checked
//! raw reads and writes of the metadata alone, because forming one big `&mut` slice would
//! alias live allocations, and turns the offsets returned here into pointers. So corruption
//! can make this panic or hand out wrong offsets, but can't by itself make it touch memory
//! outside the heap.

/// Bytes per allocation unit, and the guaranteed alignment of every allocation.
pub const UNIT: usize = 16;
const WORDS_PER_UNIT: usize = UNIT / 8;

const CLASSES: usize = 32;
const NIL: u32 = u32::MAX;
const IN_USE: u64 = 1 << 63;
const SIZE_MASK: u64 = 0xffff_ffff;

/// Why memory couldn't be allocated.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AllocError {
    /// No free chunk is known to fit, though the heap may hold enough in smaller pieces.
    OutOfMemory,
    /// The alignment isn't a power of two, or the size overflows.
    BadRequest,
}

/// Why a free was refused. Either means the caller, or a stray write, has broken the heap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FreeError {
    /// The offset isn't the start of an allocation.
    NotAllocated,
}

/// Numbers from the allocator, for reporting and for tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct HeapStats {
    /// Payload bytes the heap could ever hand out in one piece.
    pub capacity: usize,
    pub free_bytes: usize,
    pub allocated_bytes: usize,
    pub peak_allocated_bytes: usize,
    pub allocations: usize,
    pub largest_free: usize,
}

/// The allocator's state, kept apart from the memory it manages, which every call lends it.
#[derive(Clone, Copy)]
pub struct Heap {
    free: [u32; CLASSES],
    bitmap: u32,
    units: u32,
    /// The memory's address in units, because callers need alignment in real addresses.
    base_units: u64,
    free_units: u32,
    peak_used_units: u32,
    allocations: u32,
}

/// The heap's memory, as 64-bit words.
pub trait Words {
    fn len(&self) -> usize;
    fn get(&self, word: usize) -> u64;
    fn set(&mut self, word: usize, value: u64);
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Words for [u64] {
    fn len(&self) -> usize {
        <[u64]>::len(self)
    }
    fn get(&self, word: usize) -> u64 {
        self[word]
    }
    fn set(&mut self, word: usize, value: u64) {
        self[word] = value;
    }
}

/// How many chunks of a size class an allocation looks at, which bounds its time.
const SEARCH_LIMIT: usize = 4;

fn class_of(units: u32) -> usize {
    (31 - units.leading_zeros()) as usize
}

impl Heap {
    pub const fn empty() -> Self {
        Self {
            free: [NIL; CLASSES],
            bitmap: 0,
            units: 0,
            base_units: 0,
            free_units: 0,
            peak_used_units: 0,
            allocations: 0,
        }
    }

    /// Takes over `memory`, which is at address `base`, a multiple of [`UNIT`]. Its contents
    /// don't matter, and it must then be passed unchanged to every later call. Offsets are
    /// in bytes from `base`.
    pub fn init<M: Words + ?Sized>(&mut self, memory: &mut M, base: usize) {
        *self = Self::empty();
        self.base_units = (base / UNIT) as u64;
        let total = (Words::len(memory) / WORDS_PER_UNIT).min(NIL as usize - 1) as u32;
        // Room for one chunk and the sentinel that ends the list of neighbours.
        if total < 3 {
            return;
        }
        let units = total - 1;
        self.units = units;
        set_header(memory, 0, units, 0, false);
        set_header(memory, units, 0, units, true);
        self.free_units = units - 1;
        self.push_free(memory, 0, units);
    }

    fn push_free<M: Words + ?Sized>(&mut self, memory: &mut M, at: u32, units: u32) {
        let class = class_of(units);
        let head = self.free[class];
        set_links(memory, at, NIL, head);
        if head != NIL {
            let (_, next) = links(memory, head);
            set_links(memory, head, at, next);
        }
        self.free[class] = at;
        self.bitmap |= 1 << class;
    }

    fn unlink_free<M: Words + ?Sized>(&mut self, memory: &mut M, at: u32, units: u32) {
        let class = class_of(units);
        let (prev, next) = links(memory, at);
        if prev != NIL {
            let (before, _) = links(memory, prev);
            set_links(memory, prev, before, next);
        } else {
            self.free[class] = next;
            if next == NIL {
                self.bitmap &= !(1 << class);
            }
        }
        if next != NIL {
            let (_, after) = links(memory, next);
            set_links(memory, next, prev, after);
        }
    }

    /// A free chunk with at least `units`. A chunk from a wider class always fits, but its
    /// own class may hold one too, and using that fragments less, so a few are tried.
    fn find<M: Words + ?Sized>(&self, memory: &M, units: u32) -> Option<(u32, u32)> {
        let class = class_of(units);
        let mut at = self.free[class];
        for _ in 0..SEARCH_LIMIT {
            if at == NIL {
                break;
            }
            if size(memory, at) >= units {
                return Some((at, size(memory, at)));
            }
            at = links(memory, at).1;
        }
        let wider = if class + 1 >= CLASSES {
            0
        } else {
            self.bitmap & (u32::MAX << (class + 1))
        };
        if wider == 0 {
            return None;
        }
        let at = self.free[wider.trailing_zeros() as usize];
        Some((at, size(memory, at)))
    }

    /// Allocates `bytes` aligned to `align`, returning the payload's byte offset.
    pub fn alloc<M: Words + ?Sized>(
        &mut self,
        memory: &mut M,
        bytes: usize,
        align: usize,
    ) -> Result<usize, AllocError> {
        if !align.is_power_of_two() || bytes > (u32::MAX as usize - 1).saturating_mul(UNIT) {
            return Err(AllocError::BadRequest);
        }
        let payload = bytes.max(1).div_ceil(UNIT) as u64;
        let align_units = (align.max(UNIT) / UNIT) as u64;
        // With a stricter alignment than the unit, look for enough to cut a piece off the
        // front that's itself big enough to be a chunk.
        let slack = if align_units > 1 { align_units + 1 } else { 0 };
        // A freed chunk must be able to hold its two links, which is one unit of payload.
        let needed = 1 + payload.max(1);
        let search = needed + slack;
        if search >= NIL as u64 {
            return Err(AllocError::OutOfMemory);
        }
        let (at, units) = self.find(memory, search as u32).ok_or(AllocError::OutOfMemory)?;
        self.unlink_free(memory, at, units);

        // Cut off the unaligned front, if any, and return it to the free lists.
        let mut start = at;
        let mut have = units;
        if align_units > 1 {
            let first_payload = self.base_units + at as u64 + 1;
            let mut aligned = first_payload.next_multiple_of(align_units);
            if aligned != first_payload && aligned - first_payload < 2 {
                aligned += align_units;
            }
            let lead = (aligned - first_payload) as u32;
            if lead > 0 {
                let left = prev_size(memory, at);
                set_header(memory, at, lead, left, false);
                self.push_free(memory, at, lead);
                self.free_units -= 1;
                start = at + lead;
                have = units - lead;
                set_header(memory, start, have, lead, false);
                set_prev_size(memory, start + have, have);
            }
        }

        // Cut off the tail if the rest can stand alone as a chunk.
        let needed = needed as u32;
        if have >= needed + 2 {
            let tail = start + needed;
            let tail_units = have - needed;
            set_header(memory, tail, tail_units, needed, false);
            set_prev_size(memory, tail + tail_units, tail_units);
            self.push_free(memory, tail, tail_units);
            self.free_units -= 1;
            have = needed;
        }

        let left = prev_size(memory, start);
        set_header(memory, start, have, left, true);
        self.free_units -= have - 1;
        self.allocations += 1;
        let used = self.units.saturating_sub(1).saturating_sub(self.free_units);
        self.peak_used_units = self.peak_used_units.max(used);
        Ok((start as usize + 1) * UNIT)
    }

    /// Returns an allocation, merging it with free neighbours.
    pub fn free<M: Words + ?Sized>(&mut self, memory: &mut M, offset: usize) -> Result<(), FreeError> {
        if !offset.is_multiple_of(UNIT) || offset < UNIT || offset / UNIT > self.units as usize {
            return Err(FreeError::NotAllocated);
        }
        let mut at = (offset / UNIT - 1) as u32;
        if at >= self.units || !in_use(memory, at) || size(memory, at) < 2 {
            return Err(FreeError::NotAllocated);
        }
        let mut units = size(memory, at);
        if at + units > self.units || prev_size(memory, at + units) != units {
            return Err(FreeError::NotAllocated);
        }
        self.free_units += units - 1;
        self.allocations -= 1;

        let right = at + units;
        if !in_use(memory, right) {
            let right_units = size(memory, right);
            self.unlink_free(memory, right, right_units);
            units += right_units;
            self.free_units += 1;
        }
        let left_units = prev_size(memory, at);
        if left_units != 0 {
            let left = at - left_units;
            if !in_use(memory, left) {
                self.unlink_free(memory, left, left_units);
                at = left;
                units += left_units;
                self.free_units += 1;
            }
        }
        let left = prev_size(memory, at);
        set_header(memory, at, units, left, false);
        set_prev_size(memory, at + units, units);
        self.push_free(memory, at, units);
        Ok(())
    }

    /// The usable size of an allocation.
    pub fn usable_size<M: Words + ?Sized>(&self, memory: &M, offset: usize) -> Option<usize> {
        if !offset.is_multiple_of(UNIT) || offset < UNIT || offset / UNIT > self.units as usize {
            return None;
        }
        let at = (offset / UNIT - 1) as u32;
        (at < self.units && in_use(memory, at)).then(|| (size(memory, at) as usize - 1) * UNIT)
    }

    pub fn stats<M: Words + ?Sized>(&self, memory: &M) -> HeapStats {
        let capacity = self.units.saturating_sub(1) as usize * UNIT;
        let free_bytes = self.free_units as usize * UNIT;
        let largest_free = if self.bitmap == 0 {
            0
        } else {
            let class = 31 - self.bitmap.leading_zeros() as usize;
            let mut best = 0;
            let mut at = self.free[class];
            while at != NIL {
                best = best.max(size(memory, at));
                at = links(memory, at).1;
            }
            (best as usize - 1) * UNIT
        };
        HeapStats {
            capacity,
            free_bytes,
            allocated_bytes: capacity - free_bytes,
            peak_allocated_bytes: self.peak_used_units as usize * UNIT,
            allocations: self.allocations as usize,
            largest_free,
        }
    }

    /// Walks the whole heap and checks that its chunks and free lists agree with each other.
    /// Linear time, for tests and for hunting corruption.
    pub fn check<M: Words + ?Sized>(&self, memory: &M) -> Result<(), &'static str> {
        if self.units == 0 {
            return Ok(());
        }
        let mut at = 0;
        let mut left = 0;
        let mut free_chunks = 0;
        let mut free_units = 0;
        let mut was_free = false;
        while at < self.units {
            let units = size(memory, at);
            if units == 0 || at + units > self.units {
                return Err("chunk size out of bounds");
            }
            if prev_size(memory, at) != left {
                return Err("left neighbour's size is wrong");
            }
            if !in_use(memory, at) {
                if was_free {
                    return Err("two adjacent free chunks");
                }
                free_chunks += 1;
                free_units += units - 1;
            }
            was_free = !in_use(memory, at);
            left = units;
            at += units;
        }
        if at != self.units || prev_size(memory, at) != left || !in_use(memory, at) {
            return Err("the sentinel chunk is wrong");
        }
        if free_units != self.free_units {
            return Err("free byte count is wrong");
        }
        let mut listed = 0;
        for class in 0..CLASSES {
            let mut chunk = self.free[class];
            if (chunk != NIL) != (self.bitmap & (1 << class) != 0) {
                return Err("class bitmap is wrong");
            }
            let mut prev = NIL;
            while chunk != NIL {
                if chunk >= self.units || in_use(memory, chunk) {
                    return Err("free list holds a chunk that isn't free");
                }
                if class_of(size(memory, chunk)) != class {
                    return Err("free chunk is in the wrong class");
                }
                let (back, next) = links(memory, chunk);
                if back != prev {
                    return Err("free list back link is wrong");
                }
                listed += 1;
                if listed > free_chunks {
                    return Err("free list has too many chunks, or a cycle");
                }
                prev = chunk;
                chunk = next;
            }
        }
        if listed != free_chunks {
            return Err("a free chunk isn't on any list");
        }
        Ok(())
    }
}

fn header_word(at: u32) -> usize {
    at as usize * WORDS_PER_UNIT
}

fn set_header<M: Words + ?Sized>(memory: &mut M, at: u32, units: u32, left: u32, used: bool) {
    let word = header_word(at);
    memory.set(word, u64::from(units) | if used { IN_USE } else { 0 });
    memory.set(word + 1, u64::from(left));
}

fn size<M: Words + ?Sized>(memory: &M, at: u32) -> u32 {
    (memory.get(header_word(at)) & SIZE_MASK) as u32
}

fn in_use<M: Words + ?Sized>(memory: &M, at: u32) -> bool {
    memory.get(header_word(at)) & IN_USE != 0
}

fn prev_size<M: Words + ?Sized>(memory: &M, at: u32) -> u32 {
    memory.get(header_word(at) + 1) as u32
}

fn set_prev_size<M: Words + ?Sized>(memory: &mut M, at: u32, left: u32) {
    memory.set(header_word(at) + 1, u64::from(left));
}

fn links<M: Words + ?Sized>(memory: &M, at: u32) -> (u32, u32) {
    let word = memory.get(header_word(at + 1));
    ((word >> 32) as u32, word as u32)
}

fn set_links<M: Words + ?Sized>(memory: &mut M, at: u32, prev: u32, next: u32) {
    memory.set(header_word(at + 1), u64::from(prev) << 32 | u64::from(next));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    impl Words for Vec<u64> {
        fn len(&self) -> usize {
            Vec::len(self)
        }
        fn get(&self, word: usize) -> u64 {
            self[word]
        }
        fn set(&mut self, word: usize, value: u64) {
            self[word] = value;
        }
    }

    fn heap(bytes: usize) -> (Heap, Vec<u64>) {
        let mut memory = vec![0xdead_beef_u64; bytes / 8];
        let mut heap = Heap::empty();
        heap.init(&mut memory, 0);
        heap.check(&memory).unwrap();
        (heap, memory)
    }

    #[test]
    fn a_heap_too_small_to_hold_anything_refuses_cleanly() {
        for bytes in [0, 8, UNIT, 2 * UNIT] {
            let (mut h, mut m) = heap(bytes);
            assert_eq!(h.alloc(&mut m, 1, 1), Err(AllocError::OutOfMemory));
            assert_eq!(h.stats(&m).capacity, 0);
        }
    }

    #[test]
    fn allocations_do_not_overlap_and_are_aligned() {
        let (mut h, mut m) = heap(64 * 1024);
        let mut live: Vec<(usize, usize)> = Vec::new();
        for (i, bytes) in [1, 16, 17, 100, 4096, 3, 1000].into_iter().enumerate() {
            let align = 1 << (i * 2);
            let at = h.alloc(&mut m, bytes, align).unwrap();
            assert!(at.is_multiple_of(align.max(UNIT)), "{at} not aligned to {align}");
            assert!(at + bytes <= 64 * 1024);
            for &(other, len) in &live {
                assert!(at + bytes <= other || other + len <= at);
            }
            live.push((at, bytes));
            h.check(&m).unwrap();
        }
    }

    #[test]
    fn alignment_is_of_the_real_address_not_the_offset() {
        let base = 0x2000_1230;
        let mut m = vec![0u64; 32 * 1024];
        let mut h = Heap::empty();
        h.init(&mut m, base);
        let at = h.alloc(&mut m, 4096, 4096).unwrap();
        assert!((base + at).is_multiple_of(4096));
        h.check(&m).unwrap();
    }

    #[test]
    fn a_big_enough_chunk_is_found_behind_a_smaller_one_of_its_class() {
        let (mut h, mut m) = heap(64 * 1024);
        // Free chunks of 129 and then 200 units payload, both in one class, kept apart.
        let big = h.alloc(&mut m, 200 * UNIT, 1).unwrap();
        let _a = h.alloc(&mut m, UNIT, 1).unwrap();
        let small = h.alloc(&mut m, 130 * UNIT, 1).unwrap();
        let _b = h.alloc(&mut m, 64 * 1024 - 340 * UNIT, 1);
        h.free(&mut m, big).unwrap();
        h.free(&mut m, small).unwrap();
        assert_eq!(h.alloc(&mut m, 190 * UNIT, 1), Ok(big));
    }

    #[test]
    fn freeing_everything_restores_one_chunk() {
        let (mut h, mut m) = heap(64 * 1024);
        let whole = h.stats(&m);
        let a = h.alloc(&mut m, 100, 1).unwrap();
        let b = h.alloc(&mut m, 200, 4096).unwrap();
        let c = h.alloc(&mut m, 300, 1).unwrap();
        for at in [b, a, c] {
            h.free(&mut m, at).unwrap();
            h.check(&m).unwrap();
        }
        let after = h.stats(&m);
        assert_eq!(after.free_bytes, whole.free_bytes);
        assert_eq!(after.largest_free, whole.largest_free);
        assert_eq!(after.allocations, 0);
    }

    #[test]
    fn exact_reuse_after_free_gives_the_same_memory() {
        let (mut h, mut m) = heap(4096);
        let a = h.alloc(&mut m, 64, 1).unwrap();
        let _guard = h.alloc(&mut m, 64, 1).unwrap();
        h.free(&mut m, a).unwrap();
        assert_eq!(h.alloc(&mut m, 64, 1).unwrap(), a);
    }

    #[test]
    fn double_free_and_wild_frees_are_refused_and_change_nothing() {
        let (mut h, mut m) = heap(4096);
        let a = h.alloc(&mut m, 64, 1).unwrap();
        let b = h.alloc(&mut m, 64, 1).unwrap();
        let stats = h.stats(&m);
        for wild in [0, 1, a + 1, a + UNIT, 4096 * 2, usize::MAX - 15] {
            assert_eq!(h.free(&mut m, wild), Err(FreeError::NotAllocated), "offset {wild}");
        }
        assert_eq!(h.stats(&m), stats);
        h.free(&mut m, a).unwrap();
        assert_eq!(h.free(&mut m, a), Err(FreeError::NotAllocated));
        h.check(&m).unwrap();
        h.free(&mut m, b).unwrap();
        h.check(&m).unwrap();
    }

    #[test]
    fn impossible_requests_are_refused() {
        let (mut h, mut m) = heap(4096);
        assert_eq!(h.alloc(&mut m, 1, 3), Err(AllocError::BadRequest));
        assert_eq!(h.alloc(&mut m, 1, 0), Err(AllocError::BadRequest));
        assert_eq!(h.alloc(&mut m, usize::MAX, 1), Err(AllocError::BadRequest));
        assert_eq!(h.alloc(&mut m, 1 << 40, 1), Err(AllocError::BadRequest));
        assert_eq!(h.alloc(&mut m, 1 << 34, 1), Err(AllocError::OutOfMemory));
        assert_eq!(h.alloc(&mut m, 8, 1 << 40), Err(AllocError::OutOfMemory));
        assert_eq!(h.alloc(&mut m, 8, usize::MAX / 2 + 1), Err(AllocError::OutOfMemory));
        h.check(&m).unwrap();
    }

    #[test]
    fn zero_bytes_gets_a_distinct_freeable_allocation() {
        let (mut h, mut m) = heap(4096);
        let a = h.alloc(&mut m, 0, 1).unwrap();
        let b = h.alloc(&mut m, 0, 1).unwrap();
        assert_ne!(a, b);
        h.free(&mut m, a).unwrap();
        h.free(&mut m, b).unwrap();
        h.check(&m).unwrap();
    }

    #[test]
    fn usable_size_covers_the_request() {
        let (mut h, mut m) = heap(4096);
        let a = h.alloc(&mut m, 33, 1).unwrap();
        assert!(h.usable_size(&m, a).unwrap() >= 33);
        assert_eq!(h.usable_size(&m, a + 1), None);
        h.free(&mut m, a).unwrap();
        assert_eq!(h.usable_size(&m, a), None);
    }

    #[test]
    fn exhaustion_is_reported_then_recovers() {
        let (mut h, mut m) = heap(8192);
        let mut held = Vec::new();
        while let Ok(at) = h.alloc(&mut m, 128, 1) {
            held.push(at);
        }
        assert!(held.len() >= 30, "only {} fit", held.len());
        for at in held.drain(..) {
            h.free(&mut m, at).unwrap();
        }
        h.check(&m).unwrap();
        assert!(h.alloc(&mut m, 4096, 1024).is_ok());
    }

    #[test]
    fn the_peak_is_remembered() {
        let (mut h, mut m) = heap(8192);
        let a = h.alloc(&mut m, 1024, 1).unwrap();
        h.free(&mut m, a).unwrap();
        let stats = h.stats(&m);
        assert_eq!(stats.allocated_bytes, 0);
        assert!(stats.peak_allocated_bytes >= 1024);
    }

    #[test]
    fn page_allocations_never_put_metadata_in_the_page() {
        // The MMU and MPU drivers map these pages to user mode, so nothing the allocator
        // relies on may live inside them.
        let (mut h, mut m) = heap(256 * 1024);
        let a = h.alloc(&mut m, 4096, 4096).unwrap();
        let b = h.alloc(&mut m, 4096, 4096).unwrap();
        let c = h.alloc(&mut m, 4096, 4096).unwrap();
        for at in [a, b, c] {
            let start = at / 8;
            m[start..start + 512].fill(0xffff_ffff_ffff_ffff);
        }
        h.check(&m).unwrap();
        for at in [b, a, c] {
            h.free(&mut m, at).unwrap();
            h.check(&m).unwrap();
        }
    }

    #[test]
    fn random_workload_keeps_every_invariant() {
        for seed in 1..=20u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut rand = move |n: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % n
            };
            let bytes = 32 * 1024 + rand(64 * 1024) as usize;
            let (mut h, mut m) = heap(bytes);
            let whole = h.stats(&m);
            // Each live allocation is filled with a pattern, checked again before its free.
            let mut live: Vec<(usize, usize, u64)> = Vec::new();
            for step in 0..4_000u64 {
                if rand(5) < 3 {
                    let size = match rand(4) {
                        0 => rand(32) as usize,
                        1 => rand(512) as usize,
                        2 => rand(4096) as usize,
                        _ => 16 * (1 + rand(8) as usize),
                    };
                    let align = 1usize << rand(13);
                    if let Ok(at) = h.alloc(&mut m, size, align) {
                        assert!(at.is_multiple_of(align), "seed {seed}");
                        assert!(h.usable_size(&m, at).unwrap() >= size);
                        for &(other, len, _) in &live {
                            assert!(
                                at + size <= other || other + len <= at || size == 0 || len == 0,
                                "seed {seed}"
                            );
                        }
                        let usable = h.usable_size(&m, at).unwrap();
                        m[at / 8..(at + usable) / 8].fill(step);
                        live.push((at, usable, step));
                    }
                } else if !live.is_empty() {
                    let (at, len, tag) = live.swap_remove(rand(live.len() as u64) as usize);
                    assert!(
                        m[at / 8..(at + len) / 8].iter().all(|w| *w == tag),
                        "seed {seed}: overwritten"
                    );
                    h.free(&mut m, at).unwrap();
                }
                if step.is_multiple_of(16) {
                    h.check(&m).unwrap_or_else(|e| panic!("seed {seed} step {step}: {e}"));
                }
            }
            for (at, _, _) in live.drain(..) {
                h.free(&mut m, at).unwrap();
            }
            h.check(&m).unwrap();
            assert_eq!(h.stats(&m).free_bytes, whole.free_bytes, "seed {seed}: leaked");
        }
    }
}
