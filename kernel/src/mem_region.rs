//! What the kernel heap (`hermes::mem`) and heaps of their own (`hermes::kheap`) share: their memory, reached
//! one metadata word at a time so as not to alias allocations, and how hard they look for damage.

use core::ptr::NonNull;
use hermes_kcore::heap::{FreeError, Hardening, UNIT, Words};

/// `CONFIG_SYS_HEAP_HARDENING_*`: what every heap checks.
#[cfg(CONFIG_SYS_HEAP_HARDENING_EXTREME)]
pub(crate) const HARDENING: Hardening = Hardening::Extreme;
#[cfg(CONFIG_SYS_HEAP_HARDENING_FULL)]
pub(crate) const HARDENING: Hardening = Hardening::Full;
#[cfg(not(any(CONFIG_SYS_HEAP_HARDENING_FULL, CONFIG_SYS_HEAP_HARDENING_EXTREME)))]
pub(crate) const HARDENING: Hardening = Hardening::Basic;

/// A heap's memory.
#[derive(Clone, Copy)]
pub(crate) struct Region {
    start: *mut u64,
    words: usize,
}

// SAFETY: the pointer is to memory only the heap and allocation owners use.
unsafe impl Send for Region {}

impl Region {
    pub(crate) const EMPTY: Self = Self {
        start: core::ptr::null_mut(),
        words: 0,
    };

    /// The part of `size` bytes at `start` that's aligned for the allocator.
    pub(crate) fn over(start: *mut u8, size: usize) -> Self {
        let padding = start.align_offset(UNIT).min(size);
        Self {
            // SAFETY: stays within the region, or `words` below is zero.
            start: unsafe { start.add(padding) }.cast(),
            words: (size - padding) / 8,
        }
    }

    /// The address offsets are from.
    pub(crate) fn base(&self) -> usize {
        self.start as usize
    }

    /// The allocation at `offset`, which the allocator gave.
    pub(crate) fn pointer(&self, offset: usize) -> NonNull<u8> {
        assert!(offset < self.words * 8, "an allocation outside its heap");
        // SAFETY: inside the region, by the check above, so never null.
        unsafe { NonNull::new_unchecked(self.start.cast::<u8>().add(offset)) }
    }

    /// Where `memory` is in the region, if it's in it.
    pub(crate) fn offset_of(&self, memory: NonNull<u8>) -> Option<usize> {
        let offset = (memory.as_ptr() as usize).wrapping_sub(self.start as usize);
        (offset < self.words * 8).then_some(offset)
    }
}

impl Words for Region {
    fn len(&self) -> usize {
        self.words
    }

    fn get(&self, word: usize) -> u64 {
        assert!(word < self.words, "heap metadata out of bounds");
        // SAFETY: in bounds by the check above, and aligned because the region is. Metadata
        // words are never inside a live allocation.
        unsafe { self.start.add(word).read() }
    }

    fn set(&mut self, word: usize, value: u64) {
        assert!(word < self.words, "heap metadata out of bounds");
        // SAFETY: as in `get`.
        unsafe { self.start.add(word).write(value) }
    }
}

/// A heap's hardening found it damaged. There's no going on from that.
pub(crate) fn corrupted() -> ! {
    panic!("heap corrupted")
}

/// A free, or a look at an allocation, was refused.
pub(crate) fn refused(error: FreeError) -> ! {
    match error {
        FreeError::NotAllocated => panic!("freed memory that isn't allocated"),
        FreeError::Corrupted(what) => panic!("heap corrupted: {what}"),
    }
}
