//! Heaps of their own, Zephyr's `k_heap`: each a static buffer with its own allocator, whose allocations
//! can wait for room, with a timeout, as a semaphore's take can.
//!
//! ```ignore
//! k_heap_define!(FRAMES, 4096);
//! let frame = FRAMES.alloc(256, Timeout::from_millis(10))?;
//! // ...
//! unsafe { FRAMES.free(frame) };
//! ```
//!
//! The allocator is `kcore::heap`'s, as the kernel heap's is (`hermes::mem`), so each operation takes
//! bounded time with interrupts masked, and is usable from an interrupt handler with `NoWait`. A heap is
//! set up the first time it's used. A free wakes everyone waiting, who each look again in turn, most urgent
//! first, as Zephyr's does: what one frees can be enough for several, or for none.
//!
//! `CONFIG_SYS_HEAP_HARDENING_*` applies here as to the kernel heap. `CONFIG_MULTI_HEAP` adds [`multi`]:
//! several heaps behind one allocator that chooses among them.

use crate::lock::{KCell, KernelGuard};
use crate::time::Timeout;
use core::cell::UnsafeCell;
use core::ptr::NonNull;
use hermes_kcore::heap::{Heap, UNIT};

pub use hermes_kcore::heap::HeapStats;

#[cfg(CONFIG_MULTI_HEAP)]
pub mod multi;

/// Why a heap couldn't give what was asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HeapError {
    /// `NoWait`, and there wasn't room.
    WouldBlock,
    /// There wasn't room before the timeout ran out.
    TimedOut,
    /// The alignment isn't a power of two, or the size is more than any heap could hold.
    BadRequest,
}

/// The memory of a heap of `N` bytes, aligned for the allocator.
#[repr(C, align(16))]
pub struct HeapBuffer<const N: usize>(UnsafeCell<[u8; N]>);

// SAFETY: the allocator hands out disjoint pieces of it, and keeps its own metadata under the kernel lock.
unsafe impl<const N: usize> Sync for HeapBuffer<N> {}

impl<const N: usize> HeapBuffer<N> {
    pub const fn new() -> Self {
        Self(UnsafeCell::new([0; N]))
    }

    /// Where it is, and how big.
    pub fn region(&'static self) -> (*mut u8, usize) {
        (self.0.get().cast(), N)
    }
}

impl<const N: usize> Default for HeapBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

struct State {
    heap: Heap,
    region: crate::mem_region::Region,
    ready: bool,
}

/// A heap of its own: `k_heap`. Declare one with [`k_heap_define!`](crate::k_heap_define).
pub struct KHeap {
    buffer: fn() -> (*mut u8, usize),
    state: KCell<State>,
    #[cfg(CONFIG_MULTITHREADING)]
    waiters: KCell<crate::thread::WaitList>,
}

impl KHeap {
    /// Over the memory `buffer` gives, which nothing else may use.
    pub const fn new(buffer: fn() -> (*mut u8, usize)) -> Self {
        Self {
            buffer,
            state: KCell::new(State {
                heap: Heap::empty(),
                region: crate::mem_region::Region::EMPTY,
                ready: false,
            }),
            #[cfg(CONFIG_MULTITHREADING)]
            waiters: KCell::new(crate::thread::WaitList::new()),
        }
    }

    fn state<'a>(&'static self, guard: &'a mut KernelGuard) -> &'a mut State {
        let state = self.state.get(&mut guard.token);
        if !state.ready {
            let (start, size) = (self.buffer)();
            state.region = crate::mem_region::Region::over(start, size);
            let base = state.region.base();
            state
                .heap
                .init_hardened(&mut state.region, base, crate::mem_region::HARDENING);
            state.ready = true;
        }
        state
    }

    /// One try, with the lock held.
    fn try_alloc(&'static self, guard: &mut KernelGuard, size: usize, align: usize) -> Result<NonNull<u8>, HeapError> {
        let state = self.state(guard);
        match state.heap.alloc(&mut state.region, size, align) {
            Ok(offset) => Ok(state.region.pointer(offset)),
            Err(hermes_kcore::heap::AllocError::BadRequest) => Err(HeapError::BadRequest),
            Err(hermes_kcore::heap::AllocError::OutOfMemory) => Err(HeapError::WouldBlock),
            Err(hermes_kcore::heap::AllocError::Corrupted) => crate::mem_region::corrupted(),
        }
    }

    /// Allocates `size` bytes aligned to `align`, a power of two, waiting up to `timeout` for a free to make
    /// room: `k_heap_aligned_alloc`. Only `NoWait` from an interrupt handler.
    pub fn aligned_alloc(&'static self, align: usize, size: usize, timeout: Timeout) -> Result<NonNull<u8>, HeapError> {
        #[cfg(CONFIG_MULTITHREADING)]
        {
            use hermes_drivers::timer::{SysTimer, Timer};
            let deadline = match timeout {
                Timeout::Ticks(ticks) => Some(crate::time::now().saturating_add(ticks)),
                _ => None,
            };
            loop {
                let mut guard = KernelGuard::lock();
                match self.try_alloc(&mut guard, size, align) {
                    Err(HeapError::WouldBlock) => {}
                    result => return result,
                }
                let left = match (timeout, deadline) {
                    (Timeout::NoWait, _) => return Err(HeapError::WouldBlock),
                    (_, Some(deadline)) => {
                        let now = SysTimer::now();
                        if now >= deadline {
                            return Err(HeapError::TimedOut);
                        }
                        Timeout::Ticks(deadline - now)
                    }
                    _ => Timeout::Forever,
                };
                if crate::thread::wait(guard, &self.waiters, left).is_err() {
                    // One last look: a free can come just as the time runs out.
                    let mut guard = KernelGuard::lock();
                    return self.try_alloc(&mut guard, size, align).map_err(|error| match error {
                        HeapError::WouldBlock => HeapError::TimedOut,
                        other => other,
                    });
                }
            }
        }
        #[cfg(not(CONFIG_MULTITHREADING))]
        {
            let mut refused = None;
            crate::sync::poll(timeout, |guard| match self.try_alloc(guard, size, align) {
                Err(HeapError::WouldBlock) => None,
                Err(error) => {
                    refused = Some(error);
                    Some(None)
                }
                Ok(memory) => Some(Some(memory)),
            })
            .map_err(|error| match error {
                crate::sync::WaitError::WouldBlock => HeapError::WouldBlock,
                crate::sync::WaitError::TimedOut => HeapError::TimedOut,
            })?
            .ok_or(refused.unwrap_or(HeapError::BadRequest))
        }
    }

    /// [`KHeap::aligned_alloc`] with the allocator's own alignment, 16: `k_heap_alloc`.
    pub fn alloc(&'static self, size: usize, timeout: Timeout) -> Result<NonNull<u8>, HeapError> {
        self.aligned_alloc(UNIT, size, timeout)
    }

    /// `count` of `size` bytes each, zeroed: `k_heap_calloc`.
    pub fn calloc(&'static self, count: usize, size: usize, timeout: Timeout) -> Result<NonNull<u8>, HeapError> {
        let bytes = count.checked_mul(size).ok_or(HeapError::BadRequest)?;
        let memory = self.alloc(bytes, timeout)?;
        // SAFETY: the allocation is at least `bytes` long, and only ours.
        unsafe { memory.as_ptr().write_bytes(0, bytes) };
        Ok(memory)
    }

    /// Gives memory back, and wakes everyone waiting for room: `k_heap_free`. Panics if it isn't an
    /// allocation of this heap's, or if hardening finds it damaged.
    ///
    /// # Safety
    /// Nothing may use the memory afterwards.
    pub unsafe fn free(&'static self, memory: NonNull<u8>) {
        let mut guard = KernelGuard::lock();
        let state = self.state(&mut guard);
        let offset = state
            .region
            .offset_of(memory)
            .expect("freed memory that isn't this heap's");
        if let Err(error) = state.heap.free(&mut state.region, offset) {
            crate::mem_region::refused(error);
        }
        #[cfg(CONFIG_MULTITHREADING)]
        {
            let waiters = self.waiters.get(&mut guard.token) as *mut crate::thread::WaitList;
            let k = crate::thread::kernel(&mut guard);
            // SAFETY: `waiters` came from a live KCell and the lock is still held.
            if k.wake_all(unsafe { &mut *waiters }) > 0 {
                crate::thread::reschedule_unless_isr();
            }
        }
    }

    /// Makes an allocation `size` bytes long, keeping what it held up to the smaller of the two: in place if
    /// it fits already, and otherwise moved, waiting up to `timeout` for room. `k_heap_realloc`. On failure
    /// the old one is untouched and still the caller's.
    ///
    /// # Safety
    /// `memory` is a live allocation of this heap's. On success, only the result may be used.
    pub unsafe fn realloc(
        &'static self,
        memory: NonNull<u8>,
        size: usize,
        timeout: Timeout,
    ) -> Result<NonNull<u8>, HeapError> {
        let had = {
            let mut guard = KernelGuard::lock();
            let state = self.state(&mut guard);
            let offset = state
                .region
                .offset_of(memory)
                .expect("reallocating memory that isn't this heap's");
            match state.heap.checked_size(&state.region, offset) {
                Ok(had) => had,
                Err(error) => crate::mem_region::refused(error),
            }
        };
        if size <= had {
            return Ok(memory);
        }
        let moved = self.alloc(size, timeout)?;
        // SAFETY: both are live and distinct, and `had` is no more than either holds.
        unsafe {
            core::ptr::copy_nonoverlapping(memory.as_ptr(), moved.as_ptr(), had);
            self.free(memory);
        }
        Ok(moved)
    }

    /// How much an allocation can hold, which is at least what was asked for.
    pub fn usable_size(&'static self, memory: NonNull<u8>) -> Option<usize> {
        let mut guard = KernelGuard::lock();
        let state = self.state(&mut guard);
        let offset = state.region.offset_of(memory)?;
        state.heap.usable_size(&state.region, offset)
    }

    /// Whether `memory` is inside this heap's buffer.
    pub fn contains(&'static self, memory: NonNull<u8>) -> bool {
        let (start, size) = (self.buffer)();
        (memory.as_ptr() as usize).wrapping_sub(start as usize) < size
    }

    /// Free, allocated and most ever allocated bytes: `sys_heap_runtime_stats_get`. Always kept.
    pub fn stats(&'static self) -> HeapStats {
        let mut guard = KernelGuard::lock();
        let state = self.state(&mut guard);
        state.heap.stats(&state.region)
    }

    /// Starts the most ever allocated again from what's allocated now: `sys_heap_runtime_stats_reset_max`.
    pub fn reset_peak(&'static self) {
        let mut guard = KernelGuard::lock();
        self.state(&mut guard).heap.reset_peak();
    }

    /// Checks all its metadata, and each allocation's canary with `SYS_HEAP_HARDENING_FULL`.
    pub fn check(&'static self) -> Result<(), &'static str> {
        let mut guard = KernelGuard::lock();
        let state = self.state(&mut guard);
        state.heap.check(&state.region)
    }
}

/// Declares a static heap of `bytes`: `k_heap_define!(NAME, 4096);`, Zephyr's `K_HEAP_DEFINE`.
#[macro_export]
macro_rules! k_heap_define {
    ($name:ident, $bytes:expr) => {
        static $name: $crate::kheap::KHeap = {
            static BUFFER: $crate::kheap::HeapBuffer<{ $bytes }> = $crate::kheap::HeapBuffer::new();
            fn buffer() -> (*mut u8, usize) {
                BUFFER.region()
            }
            $crate::kheap::KHeap::new(buffer)
        };
    };
}
