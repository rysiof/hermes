//! Dynamic memory: the kernel heap, over all the RAM the image doesn't otherwise use.
//!
//! This is also Rust's global allocator, so `alloc::boxed::Box` and friends work anywhere
//! interrupts may be masked, including in interrupt handlers.

use crate::lock::{KCell, KernelGuard};
use crate::mem_region::Region;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::NonNull;
use hermes_kcore::heap::Heap;

pub use hermes_kcore::heap::{AllocError, HeapStats};

struct State {
    heap: Heap,
    region: Region,
}

static STATE: KCell<State> = KCell::new(State {
    heap: Heap::empty(),
    region: Region::EMPTY,
});

#[cfg(not(CONFIG_ARCH_POSIX))]
fn raw_region() -> (*mut u8, usize) {
    unsafe extern "C" {
        // Only the addresses matter, so the type is an opaque placeholder.
        static mut __heap_start: u8;
        static __heap_end: u8;
    }
    let start = &raw mut __heap_start;
    // `mm` has the top of it for its frames, whichever came first, as this doesn't change.
    #[cfg(CONFIG_MM)]
    let end = crate::mm::frame_pool().0;
    #[cfg(not(CONFIG_MM))]
    let end = &raw const __heap_end as usize;
    (start, end.saturating_sub(start as usize))
}

#[cfg(CONFIG_ARCH_POSIX)]
fn raw_region() -> (*mut u8, usize) {
    hermes_arch::heap_region()
}

pub(crate) fn init() {
    let (start, mut size) = raw_region();
    if hermes_config::HEAP_MAX_SIZE != 0 {
        size = size.min(hermes_config::HEAP_MAX_SIZE as usize);
    }
    let mut region = Region::over(start, size);
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    let base = region.base();
    state
        .heap
        .init_hardened(&mut region, base, crate::mem_region::HARDENING);
    state.region = region;
}

/// Allocates `size` bytes aligned to `align`, which is a power of two.
pub fn alloc(size: usize, align: usize) -> Result<NonNull<u8>, AllocError> {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    match state.heap.alloc(&mut state.region, size, align) {
        Ok(offset) => Ok(state.region.pointer(offset)),
        Err(AllocError::Corrupted) => crate::mem_region::corrupted(),
        Err(error) => Err(error),
    }
}

/// Allocates zeroed memory, like [`alloc`].
pub fn alloc_zeroed(size: usize, align: usize) -> Result<NonNull<u8>, AllocError> {
    let memory = alloc(size, align)?;
    // SAFETY: the allocation is at least `size` bytes, and exclusively ours.
    unsafe { memory.as_ptr().write_bytes(0, size) };
    Ok(memory)
}

/// Returns memory from [`alloc`]. Panics if `memory` isn't a live allocation, because the
/// only way that happens is a bug that has probably damaged something already.
///
/// # Safety
/// Nothing may use the memory afterwards.
pub unsafe fn free(memory: NonNull<u8>) {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    let offset = state
        .region
        .offset_of(memory)
        .expect("freed memory that isn't allocated");
    if let Err(error) = state.heap.free(&mut state.region, offset) {
        crate::mem_region::refused(error);
    }
}

/// Current numbers. The largest free chunk takes a walk of one free list, with interrupts
/// masked, so this isn't for hot paths.
pub fn stats() -> HeapStats {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    state.heap.stats(&state.region)
}

/// Checks all the heap's metadata. Linear in its size, with interrupts masked.
pub fn check() -> Result<(), &'static str> {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    state.heap.check(&state.region)
}

struct KernelAllocator;

// SAFETY: `alloc` returns exclusive memory of at least the requested size and alignment, or
// null, and `dealloc` only frees what it gets back.
unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        alloc(layout.size(), layout.align()).map_or(core::ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, memory: *mut u8, _layout: Layout) {
        // SAFETY: the allocator API promises this came from `alloc` and is finished with.
        unsafe { free(NonNull::new_unchecked(memory)) };
    }
}

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator;
