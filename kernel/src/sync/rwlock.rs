//! A readers-writer lock around some data.
//!
//! Without threads there's no one to share with, so this isn't there, like [`crate::sync::Mutex`].
//! There's no priority inheritance: readers can be many, and it would have to reach all of them.

use crate::lock::{KCell, KernelGuard};
use crate::sync::WaitError;
use crate::thread::{self, WaitList};
use crate::time::Timeout;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use hermes_kcore::sync::rwlock::{Handoff, RwState};

/// Data that many threads can read at once, or one can write. Once a writer is waiting, new readers
/// wait behind it, which means a thread taking a read lock twice can deadlock against one.
pub struct RwLock<T> {
    state: KCell<RwState>,
    readers: KCell<WaitList>,
    writers: KCell<WaitList>,
    value: UnsafeCell<T>,
}

// SAFETY: writers get the value alone, and readers share it, so it has to be Sync as well as Send.
unsafe impl<T: Send + Sync> Sync for RwLock<T> {}

impl<T> RwLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            state: KCell::new(RwState::new()),
            readers: KCell::new(WaitList::new()),
            writers: KCell::new(WaitList::new()),
            value: UnsafeCell::new(value),
        }
    }

    fn waiting(&'static self, guard: &mut KernelGuard) -> (bool, bool) {
        (
            !self.readers.get(&mut guard.token).is_empty(),
            !self.writers.get(&mut guard.token).is_empty(),
        )
    }

    /// Waits up to `timeout` to share the value.
    pub fn read(&'static self, timeout: Timeout) -> Result<RwReadGuard<T>, WaitError> {
        let mut guard = KernelGuard::lock();
        let (_, writers_waiting) = self.waiting(&mut guard);
        if !self.state.get(&mut guard.token).try_read(writers_waiting) {
            // Success means whoever woke it has already counted it in.
            thread::wait(guard, &self.readers, timeout)?;
        }
        Ok(RwReadGuard {
            lock: self,
            not_send: PhantomData,
        })
    }

    /// Waits up to `timeout` to have the value alone.
    pub fn write(&'static self, timeout: Timeout) -> Result<RwWriteGuard<T>, WaitError> {
        let mut guard = KernelGuard::lock();
        if !self.state.get(&mut guard.token).try_write()
            && let Err(error) = thread::wait(guard, &self.writers, timeout)
        {
            let mut guard = KernelGuard::lock();
            let (readers, writers) = self.waiting(&mut guard);
            let handoff = self.state.get(&mut guard.token).writer_gave_up(readers, writers);
            self.apply(&mut guard, handoff);
            return Err(error);
        }
        Ok(RwWriteGuard {
            lock: self,
            not_send: PhantomData,
        })
    }

    fn apply(&'static self, guard: &mut KernelGuard, handoff: Handoff) {
        match handoff {
            Handoff::Nobody => return,
            Handoff::Writer => {
                self.state.get(&mut guard.token).grant_writer();
                let writers = self.writers.get(&mut guard.token) as *mut WaitList;
                // SAFETY: from a live KCell, with the lock held.
                thread::kernel(guard).wake_one(unsafe { &mut *writers });
            }
            Handoff::Readers => {
                let readers = self.readers.get(&mut guard.token) as *mut WaitList;
                // SAFETY: from a live KCell, with the lock held.
                while thread::kernel(guard).wake_one(unsafe { &mut *readers }).is_some() {
                    self.state.get(&mut guard.token).grant_reader();
                }
            }
        }
        thread::reschedule_unless_isr();
    }
}

/// A shared hold on a [`RwLock`]'s value.
pub struct RwReadGuard<T: 'static> {
    lock: &'static RwLock<T>,
    not_send: PhantomData<*mut ()>,
}

impl<T> Deref for RwReadGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: while there are readers, there's no writer.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> Drop for RwReadGuard<T> {
    fn drop(&mut self) {
        let mut guard = KernelGuard::lock();
        let (readers, writers) = self.lock.waiting(&mut guard);
        let handoff = self.lock.state.get(&mut guard.token).release_read(readers, writers);
        self.lock.apply(&mut guard, handoff);
    }
}

/// An exclusive hold on a [`RwLock`]'s value.
pub struct RwWriteGuard<T: 'static> {
    lock: &'static RwLock<T>,
    not_send: PhantomData<*mut ()>,
}

impl<T> Deref for RwWriteGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: a writer has the value alone.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for RwWriteGuard<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: a writer has the value alone, and this guard is borrowed exclusively.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for RwWriteGuard<T> {
    fn drop(&mut self) {
        let mut guard = KernelGuard::lock();
        let (readers, writers) = self.lock.waiting(&mut guard);
        let handoff = self.lock.state.get(&mut guard.token).release_write(readers, writers);
        self.lock.apply(&mut guard, handoff);
    }
}
