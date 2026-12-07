//! Memory an Ethernet controller shares, for its rings and buffers: ordinary, cacheable RAM in a static, whose
//! addresses are the physical ones on every board this runs on. Where a controller can't see into a cache,
//! each access does what's needed, as each line is only ever written by one side at a time.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use hermes_kcore::virtio::SharedMemory;

unsafe extern "Rust" {
    /// Puts what's been written where a device can see it.
    safe fn hermes_dma_clean(address: usize, size: usize);
    /// Has the next read of this come from where a device can have written it.
    safe fn hermes_dma_forget(address: usize, size: usize);
}

/// Orders everything a controller can see, in memory and registers, against everything after it. It's also a
/// fence to the compiler, as assembly with no `nomem` might read or write any memory.
pub fn barrier() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: changes nothing but the order of memory accesses.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags))
    };
    #[cfg(target_arch = "arm")]
    // SAFETY: as above. Every Arm this runs on with an Ethernet controller is v7 or later, which has it.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags))
    };
    #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
    // SAFETY: as above.
    unsafe {
        core::arch::asm!("fence iorw, iorw", options(nostack, preserves_flags))
    };
    // x86 keeps stores in order, to memory and to registers that aren't write-combining, and a locked
    // instruction or mfence, which this is, orders loads too.
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    core::sync::atomic::fence(Ordering::SeqCst);
}

/// The memory, aligned to a page so that everything in it can be as aligned as a controller needs.
#[repr(C, align(4096))]
pub struct DmaBlock<const SIZE: usize> {
    bytes: UnsafeCell<[u8; SIZE]>,
    taken: AtomicBool,
}

// SAFETY: only reached through the one `Memory` that `take` gives out.
unsafe impl<const SIZE: usize> Sync for DmaBlock<SIZE> {}

impl<const SIZE: usize> DmaBlock<SIZE> {
    pub const fn new() -> Self {
        Self {
            bytes: UnsafeCell::new([0; SIZE]),
            taken: AtomicBool::new(false),
        }
    }

    /// The block as shared memory, once: a second asking gets nothing, so that there's only ever one.
    pub fn take(&'static self) -> Option<Memory> {
        if self.taken.swap(true, Ordering::AcqRel) {
            return None;
        }
        Some(Memory {
            base: self.bytes.get() as usize,
            size: SIZE,
        })
    }
}

impl<const SIZE: usize> Default for DmaBlock<SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

/// A `DmaBlock` in use. Holds an address rather than a reference, as a controller writes to it too.
pub struct Memory {
    base: usize,
    size: usize,
}

impl Memory {
    /// Another handle on the same memory, for an interrupt handler that only looks in it.
    pub fn alias(&self) -> Self {
        Self {
            base: self.base,
            size: self.size,
        }
    }

    fn at(&self, offset: usize, length: usize) -> usize {
        assert!(offset + length <= self.size, "{offset:#x} outside shared memory");
        self.base + offset
    }
}

impl SharedMemory for Memory {
    fn base(&self) -> u64 {
        self.base as u64
    }

    fn size(&self) -> usize {
        self.size
    }

    fn load16(&self, offset: usize) -> u16 {
        hermes_dma_forget(self.at(offset, 2), 2);
        // SAFETY: inside the block, which `at` checks, and a controller writes to this behind the compiler's
        // back, hence volatile. Descriptors are aligned to 16 bytes, so their fields are to their widths.
        unsafe { (self.at(offset, 2) as *const u16).read_volatile() }.to_le()
    }

    fn load32(&self, offset: usize) -> u32 {
        hermes_dma_forget(self.at(offset, 4), 4);
        // SAFETY: as in `load16`.
        unsafe { (self.at(offset, 4) as *const u32).read_volatile() }.to_le()
    }

    fn store16(&mut self, offset: usize, value: u16) {
        // SAFETY: as in `load16`.
        unsafe { (self.at(offset, 2) as *mut u16).write_volatile(value.to_le()) }
        hermes_dma_clean(self.at(offset, 2), 2);
    }

    fn store32(&mut self, offset: usize, value: u32) {
        // SAFETY: as in `load16`.
        unsafe { (self.at(offset, 4) as *mut u32).write_volatile(value.to_le()) }
        hermes_dma_clean(self.at(offset, 4), 4);
    }

    fn read(&self, offset: usize, out: &mut [u8]) {
        hermes_dma_forget(self.at(offset, out.len()), out.len());
        // SAFETY: inside the block, and it's not `out`. A buffer's the controller's only between being given
        // to it and the barrier after it's seen to be done with, which keep this copy on the right side.
        unsafe { core::ptr::copy_nonoverlapping(self.at(offset, out.len()) as *const u8, out.as_mut_ptr(), out.len()) }
    }

    fn write(&mut self, offset: usize, data: &[u8]) {
        // SAFETY: as in `read`.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.at(offset, data.len()) as *mut u8, data.len()) }
        hermes_dma_clean(self.at(offset, data.len()), data.len());
    }

    fn barrier(&self) {
        barrier();
    }
}
