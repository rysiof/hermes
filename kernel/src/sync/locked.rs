//! Data with a mutex around it, so that it can't be reached without holding the mutex.

use crate::sync::{Mutex, MutexError};
use crate::time::Timeout;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

/// A [`Mutex`] and what it protects. Unlike a bare `Mutex` it isn't recursive, because two guards
/// on one thread would be two `&mut` to the same value: locking it again is an error.
pub struct Locked<T> {
    mutex: Mutex,
    value: UnsafeCell<T>,
}

// SAFETY: the mutex allows one thread at a time to the value, which may move between threads.
unsafe impl<T: Send> Sync for Locked<T> {}

impl<T> Locked<T> {
    pub const fn new(value: T) -> Self {
        Self {
            mutex: Mutex::new(),
            value: UnsafeCell::new(value),
        }
    }

    /// Waits up to `timeout` for the value. [`MutexError::Recursive`] if this thread has it.
    pub fn lock(&'static self, timeout: Timeout) -> Result<LockedGuard<T>, MutexError> {
        self.mutex.lock_once(timeout)?;
        Ok(LockedGuard {
            lock: self,
            not_send: PhantomData,
        })
    }
}

/// Access to a [`Locked`]'s value. Only the thread that took the mutex can release it, so this
/// stays on that thread.
pub struct LockedGuard<T: 'static> {
    lock: &'static Locked<T>,
    not_send: PhantomData<*mut ()>,
}

impl<T> LockedGuard<T> {
    pub(crate) fn mutex(&self) -> &'static Mutex {
        &self.lock.mutex
    }
}

impl<T> Deref for LockedGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: holding the mutex, shown by this guard's existence.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for LockedGuard<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: holding the mutex, and the guard is borrowed exclusively.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for LockedGuard<T> {
    fn drop(&mut self) {
        self.lock.mutex.unlock().expect("a guard's thread holds the mutex");
    }
}
