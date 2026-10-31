//! Memory slabs: fixed-size blocks from a pool of a fixed number, in constant time.

use crate::lock::{KCell, KernelGuard};
use crate::sync::WaitError;
use crate::time::Timeout;
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::ops::{Deref, DerefMut};
use hermes_kcore::sync::pool::IndexPool;

/// `N` blocks, each holding a `T`. Getting one or giving it back takes constant time with
/// interrupts masked, so it's usable from an interrupt handler, with `Timeout::NoWait`. Where
/// Zephyr hands out untyped blocks, this hands out a value, which goes back by itself when dropped.
pub struct MemSlab<T, const N: usize> {
    blocks: UnsafeCell<[MaybeUninit<T>; N]>,
    pool: KCell<IndexPool<N>>,
    #[cfg(CONFIG_MULTITHREADING)]
    waiters: KCell<crate::thread::WaitList>,
}

// SAFETY: the pool gives each block to one owner at a time, and owners may be on any thread.
unsafe impl<T: Send, const N: usize> Sync for MemSlab<T, N> {}

impl<T: Send + 'static, const N: usize> MemSlab<T, N> {
    pub const fn new() -> Self {
        Self {
            blocks: UnsafeCell::new([const { MaybeUninit::uninit() }; N]),
            pool: KCell::new(IndexPool::new()),
            #[cfg(CONFIG_MULTITHREADING)]
            waiters: KCell::new(crate::thread::WaitList::new()),
        }
    }

    /// Puts `value` in a block, waiting up to `timeout` for one to be free.
    pub fn alloc(&'static self, value: T, timeout: Timeout) -> Result<SlabBox<T, N>, WaitError> {
        let index = self.take_block(timeout)?;
        // SAFETY: the pool just gave this block to this thread alone, and it's in bounds.
        unsafe { self.block(index).write(value) };
        Ok(SlabBox { slab: self, index })
    }

    fn block(&'static self, index: usize) -> *mut T {
        assert!(index < N);
        // SAFETY: in bounds, as just checked, and it stays a raw pointer here.
        unsafe { self.blocks.get().cast::<T>().add(index) }
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn take_block(&'static self, timeout: Timeout) -> Result<usize, WaitError> {
        use crate::thread::{self, WaitData};
        let mut guard = KernelGuard::lock();
        if let Some(index) = self.pool.get(&mut guard.token).alloc() {
            return Ok(index);
        }
        // Whoever frees a block hands it over directly.
        thread::wait_with(guard, &self.waiters, timeout, WaitData::NONE).map(|data| data.a as usize)
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn take_block(&'static self, timeout: Timeout) -> Result<usize, WaitError> {
        crate::sync::poll(timeout, |guard| self.pool.get(&mut guard.token).alloc())
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn give_block(&'static self, index: usize) {
        use crate::thread::{self, WaitData, WaitList};
        let mut guard = KernelGuard::lock();
        let waiters = self.waiters.get(&mut guard.token) as *mut WaitList;
        let k = thread::kernel(&mut guard);
        // SAFETY: from a live KCell, with the lock held.
        if let Some(waiter) = k.first_waiter(unsafe { &*waiters }) {
            k.set_wait_data(
                waiter,
                WaitData {
                    a: index as u32,
                    ..WaitData::NONE
                },
            );
            // SAFETY: as above.
            k.wake_waiter(unsafe { &mut *waiters }, waiter);
            thread::reschedule_unless_isr();
        } else {
            self.pool.get(&mut guard.token).free(index);
        }
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn give_block(&'static self, index: usize) {
        let mut guard = KernelGuard::lock();
        self.pool.get(&mut guard.token).free(index);
    }

    /// How many blocks are free.
    pub fn available(&'static self) -> usize {
        let mut guard = KernelGuard::lock();
        self.pool.get(&mut guard.token).available()
    }
}

impl<T: Send + 'static, const N: usize> Default for MemSlab<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// A value in a block of a [`MemSlab`], which is returned when this is dropped.
pub struct SlabBox<T: Send + 'static, const N: usize> {
    slab: &'static MemSlab<T, N>,
    index: usize,
}

impl<T: Send + 'static, const N: usize> Deref for SlabBox<T, N> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: this owns the block, which `alloc` filled in.
        unsafe { &*self.slab.block(self.index) }
    }
}

impl<T: Send + 'static, const N: usize> DerefMut for SlabBox<T, N> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as above, and this is borrowed exclusively.
        unsafe { &mut *self.slab.block(self.index) }
    }
}

impl<T: Send + 'static, const N: usize> Drop for SlabBox<T, N> {
    fn drop(&mut self) {
        // SAFETY: this owns the block, and nothing can use it from here on.
        unsafe { self.slab.block(self.index).drop_in_place() };
        self.slab.give_block(self.index);
    }
}
