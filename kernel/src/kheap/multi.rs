//! Several heaps behind one allocator, Zephyr's `sys_multi_heap` (`CONFIG_MULTI_HEAP`): memory of different
//! kinds, say fast and slow, or cached and not, each a [`KHeap`] with a number of the application's own, and
//! a function that chooses which to take an allocation from by what the caller says it wants. A free finds
//! its heap by address. None of it waits: a heap without room is the chooser's to deal with.
//!
//! ```ignore
//! static MEMORY: MultiHeap<2> = MultiHeap::new(by_kind);
//! fn by_kind(heaps: &[Entry], wanted: usize, align: usize, size: usize) -> Option<NonNull<u8>> {
//!     heaps.iter().filter(|e| e.data == wanted).find_map(|e| e.heap.aligned_alloc(align, size, Timeout::NoWait).ok())
//! }
//! MEMORY.add(&FAST, FAST_KIND)?;
//! ```

use super::KHeap;
use crate::lock::{KCell, KernelGuard};
use crate::time::Timeout;
use core::ptr::NonNull;

/// One of the heaps, and what the application said about it.
#[derive(Clone, Copy)]
pub struct Entry {
    pub heap: &'static KHeap,
    pub data: usize,
}

/// What chooses a heap, and allocates from it: the heaps there are, the caller's configuration, the
/// alignment and the size.
pub type Choose = fn(heaps: &[Entry], config: usize, align: usize, size: usize) -> Option<NonNull<u8>>;

/// There's no room for another heap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Full;

/// Up to `N` heaps behind one allocator.
pub struct MultiHeap<const N: usize> {
    heaps: KCell<([Option<Entry>; N], usize)>,
    choose: Choose,
}

impl<const N: usize> MultiHeap<N> {
    /// `sys_multi_heap_init`.
    pub const fn new(choose: Choose) -> Self {
        Self {
            heaps: KCell::new(([None; N], 0)),
            choose,
        }
    }

    /// Adds a heap, with a number for the chooser to go by: `sys_multi_heap_add_heap`.
    pub fn add(&'static self, heap: &'static KHeap, data: usize) -> Result<(), Full> {
        let mut guard = KernelGuard::lock();
        let (heaps, count) = self.heaps.get(&mut guard.token);
        if *count == N {
            return Err(Full);
        }
        heaps[*count] = Some(Entry { heap, data });
        *count += 1;
        Ok(())
    }

    /// The heaps, as they are now. A copy, so the chooser runs without the kernel lock.
    fn entries(&'static self) -> ([Option<Entry>; N], usize) {
        let mut guard = KernelGuard::lock();
        *self.heaps.get(&mut guard.token)
    }

    /// `sys_multi_heap_aligned_alloc`: whatever the chooser makes of `config`.
    pub fn aligned_alloc(&'static self, config: usize, align: usize, size: usize) -> Option<NonNull<u8>> {
        let (heaps, count) = self.entries();
        let first = heaps[0]?;
        // The first `count` are all there is; the rest are filler for an array, and not passed on.
        let entries: [Entry; N] = core::array::from_fn(|i| heaps[i].unwrap_or(first));
        (self.choose)(&entries[..count], config, align, size)
    }

    /// `sys_multi_heap_alloc`.
    pub fn alloc(&'static self, config: usize, size: usize) -> Option<NonNull<u8>> {
        self.aligned_alloc(config, hermes_kcore::heap::UNIT, size)
    }

    /// The heap `memory` is from, and its number: `sys_multi_heap_get_heap`.
    pub fn heap_of(&'static self, memory: NonNull<u8>) -> Option<Entry> {
        let (heaps, count) = self.entries();
        heaps[..count]
            .iter()
            .flatten()
            .copied()
            .find(|entry| entry.heap.contains(memory))
    }

    /// Gives memory back to whichever heap it came from: `sys_multi_heap_free`. Panics if it's none of them.
    ///
    /// # Safety
    /// As [`KHeap::free`].
    pub unsafe fn free(&'static self, memory: NonNull<u8>) {
        let entry = self
            .heap_of(memory)
            .expect("freed memory that isn't from any of the heaps");
        // SAFETY: the caller's promise.
        unsafe { entry.heap.free(memory) };
    }

    /// `sys_multi_heap_aligned_realloc`: in place if it fits where it is, and otherwise from whichever heap
    /// the chooser makes of `config`. On failure the old allocation is untouched.
    ///
    /// # Safety
    /// As [`KHeap::realloc`].
    pub unsafe fn aligned_realloc(
        &'static self,
        config: usize,
        memory: NonNull<u8>,
        align: usize,
        size: usize,
    ) -> Option<NonNull<u8>> {
        let entry = self
            .heap_of(memory)
            .expect("reallocating memory that isn't from any of the heaps");
        let had = entry
            .heap
            .usable_size(memory)
            .expect("reallocating memory that isn't allocated");
        if size <= had && (memory.as_ptr() as usize).is_multiple_of(align.max(1)) {
            return Some(memory);
        }
        let moved = self.aligned_alloc(config, align, size)?;
        // SAFETY: both are live and distinct, and `had` is no more than either holds.
        unsafe {
            core::ptr::copy_nonoverlapping(memory.as_ptr(), moved.as_ptr(), had.min(size));
            entry.heap.free(memory);
        }
        Some(moved)
    }
}

/// A chooser that takes the first heap whose number is `config` with room, Zephyr's commonest use.
pub fn first_with_room(heaps: &[Entry], config: usize, align: usize, size: usize) -> Option<NonNull<u8>> {
    heaps
        .iter()
        .filter(|entry| entry.data == config)
        .find_map(|entry| entry.heap.aligned_alloc(align, size, Timeout::NoWait).ok())
}
