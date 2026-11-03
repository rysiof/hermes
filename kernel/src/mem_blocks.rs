//! Blocks of memory that can go out several at a time, contiguous or not: Zephyr's `sys_mem_blocks`, which
//! `kcore::mem_blocks` does the book-keeping for. A [`crate::sync::MemSlab`] is faster and simpler if one
//! block at a time will do. Nothing here waits for blocks to be free.
//!
//! ```ignore
//! hermes::mem_blocks!(static POOL: block = 64, count = 32);
//!
//! let mut run = POOL.alloc_contiguous(4)?;
//! run.as_mut_slice().fill(0);
//! // Back in the pool when `run` is dropped.
//! ```

use crate::lock::{KCell, KernelGuard};
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
pub use hermes_kcore::mem_blocks::{Blocks, BlocksError, BlocksStats};

#[repr(align(16))]
struct Aligned<const BYTES: usize>(UnsafeCell<MaybeUninit<[u8; BYTES]>>);

/// `BYTES` of memory in blocks of `SIZE`, with `W` words of book-keeping. [`crate::mem_blocks!`] works
/// those out from a block size and a count.
pub struct MemBlocks<const SIZE: usize, const BYTES: usize, const W: usize> {
    memory: Aligned<BYTES>,
    state: KCell<Blocks<W>>,
}

// SAFETY: the book-keeping gives each block to one owner at a time, and an owner holds only what it was given.
unsafe impl<const SIZE: usize, const BYTES: usize, const W: usize> Sync for MemBlocks<SIZE, BYTES, W> {}

/// Blocks that have been allocated, as one slice of memory. They go back when this is dropped.
pub struct BlockRun<const SIZE: usize, const BYTES: usize, const W: usize> {
    pool: &'static MemBlocks<SIZE, BYTES, W>,
    start: usize,
    count: usize,
}

impl<const SIZE: usize, const BYTES: usize, const W: usize> MemBlocks<SIZE, BYTES, W> {
    pub const fn new() -> Self {
        assert!(
            SIZE > 0 && BYTES.is_multiple_of(SIZE),
            "a pool holds a whole number of blocks"
        );
        Self {
            memory: Aligned(UnsafeCell::new(MaybeUninit::uninit())),
            state: KCell::new(Blocks::new(BYTES / SIZE)),
        }
    }

    pub const fn block_size(&self) -> usize {
        SIZE
    }

    /// A run of `count` blocks in a row.
    pub fn alloc_contiguous(&'static self, count: usize) -> Result<BlockRun<SIZE, BYTES, W>, BlocksError> {
        let mut guard = KernelGuard::lock();
        let start = self.state.get(&mut guard.token).alloc_contiguous(count)?;
        Ok(BlockRun {
            pool: self,
            start,
            count,
        })
    }

    /// Particular blocks, all of which have to be free.
    pub fn get(&'static self, start: usize, count: usize) -> Result<BlockRun<SIZE, BYTES, W>, BlocksError> {
        let mut guard = KernelGuard::lock();
        self.state.get(&mut guard.token).get(start, count)?;
        Ok(BlockRun {
            pool: self,
            start,
            count,
        })
    }

    /// True if all these blocks are free. Only an answer as of when this was asked.
    pub fn is_free(&'static self, start: usize, count: usize) -> Result<bool, BlocksError> {
        let mut guard = KernelGuard::lock();
        self.state.get(&mut guard.token).is_free(start, count)
    }

    /// One block for each place in `out`, wherever they are, all or none, in order of address. It's for what
    /// doesn't need them to be together: each is one run.
    pub fn alloc_scattered(&'static self, out: &mut [Option<BlockRun<SIZE, BYTES, W>>]) -> Result<(), BlocksError> {
        const MOST: usize = 32;
        if out.len() > MOST {
            return Err(BlocksError::Invalid);
        }
        let mut indices = [0; MOST];
        let indices = &mut indices[..out.len()];
        {
            let mut guard = KernelGuard::lock();
            self.state.get(&mut guard.token).alloc(indices)?;
        }
        for (place, &start) in out.iter_mut().zip(indices.iter()) {
            *place = Some(BlockRun {
                pool: self,
                start,
                count: 1,
            });
        }
        Ok(())
    }

    pub fn stats(&'static self) -> BlocksStats {
        let mut guard = KernelGuard::lock();
        self.state.get(&mut guard.token).stats()
    }

    /// Makes the peak what's out right now.
    pub fn reset_peak(&'static self) {
        let mut guard = KernelGuard::lock();
        self.state.get(&mut guard.token).reset_peak();
    }
}

impl<const SIZE: usize, const BYTES: usize, const W: usize> Default for MemBlocks<SIZE, BYTES, W> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const SIZE: usize, const BYTES: usize, const W: usize> BlockRun<SIZE, BYTES, W> {
    /// The index of its first block.
    pub fn start(&self) -> usize {
        self.start
    }

    /// How many blocks it is.
    pub fn count(&self) -> usize {
        self.count
    }

    pub fn as_ptr(&self) -> *mut u8 {
        // SAFETY: within the pool: `start` and `count` were checked by the book-keeping.
        unsafe { self.pool.memory.0.get().cast::<u8>().add(self.start * SIZE) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: this run has these blocks to itself until it's dropped, and this is borrowed. They could
        // have anything in them, as bytes can, but from static memory or a previous owner it's initialized.
        unsafe { core::slice::from_raw_parts_mut(self.as_ptr(), self.count * SIZE) }
    }
}

impl<const SIZE: usize, const BYTES: usize, const W: usize> Drop for BlockRun<SIZE, BYTES, W> {
    fn drop(&mut self) {
        let mut guard = KernelGuard::lock();
        let freed = self
            .pool
            .state
            .get(&mut guard.token)
            .free_contiguous(self.start, self.count);
        debug_assert!(freed.is_ok());
    }
}

/// Declares a static pool: `mem_blocks!(pub static POOL: block = 64, count = 32);`
#[macro_export]
macro_rules! mem_blocks {
    ($vis:vis static $name:ident: block = $block:expr, count = $count:expr) => {
        $vis static $name: $crate::mem_blocks::MemBlocks<{ $block }, { $block * $count }, { ($count as usize).div_ceil(32) }> =
            $crate::mem_blocks::MemBlocks::new();
    };
}
