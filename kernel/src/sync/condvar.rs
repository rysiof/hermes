//! Condition variables: waiting for something to become true of what a mutex protects.
//!
//! These have no single-threaded version, as there's no `Mutex` to go with one.

use crate::lock::{KCell, KernelGuard};
use crate::sync::{LockedGuard, Mutex, MutexError, WaitError};
use crate::thread::{self, WaitList};
use crate::time::Timeout;

/// Threads waiting for a condition. There's no state beyond who's waiting, so a notify that finds
/// nobody is gone. That's why a waiter always looks at the condition first, under the mutex.
pub struct CondVar {
    waiters: KCell<WaitList>,
}

impl CondVar {
    pub const fn new() -> Self {
        Self {
            waiters: KCell::new(WaitList::new()),
        }
    }

    /// Lets go of `mutex` and waits for a notify, as one step: a notify from whoever next gets the
    /// mutex can't be missed. Has the mutex again when it returns, however long that takes, and
    /// whether or not it timed out. If held recursively this refuses, as it couldn't let others in.
    pub fn wait(&'static self, mutex: &'static Mutex, timeout: Timeout) -> Result<(), MutexError> {
        let mut guard = KernelGuard::lock();
        mutex.release_all_for_wait(&mut guard)?;
        let result = thread::wait(guard, &self.waiters, timeout);
        mutex.lock(Timeout::Forever).expect("waiting forever can't fail");
        result.map_err(MutexError::Wait)
    }

    /// As [`CondVar::wait`], for a [`crate::sync::Locked`].
    pub fn wait_locked<T>(&'static self, guard: &mut LockedGuard<T>, timeout: Timeout) -> Result<(), WaitError> {
        self.wait(guard.mutex(), timeout).map_err(|error| match error {
            MutexError::Wait(wait) => wait,
            // It has the lock, as the guard says, and a `Locked` can't be locked twice.
            _ => unreachable!("a Locked's guard holds its mutex once"),
        })
    }

    /// Wakes the most urgent waiter, if there is one. Safe from an interrupt handler.
    pub fn notify_one(&'static self) {
        let mut guard = KernelGuard::lock();
        let waiters = self.waiters.get(&mut guard.token) as *mut WaitList;
        // SAFETY: from a live KCell, with the lock held.
        if thread::kernel(&mut guard).wake_one(unsafe { &mut *waiters }).is_some() {
            thread::reschedule_unless_isr();
        }
    }

    /// Wakes every waiter, who'll get the mutex one at a time. Safe from an interrupt handler.
    pub fn notify_all(&'static self) {
        let mut guard = KernelGuard::lock();
        let waiters = self.waiters.get(&mut guard.token) as *mut WaitList;
        // SAFETY: from a live KCell, with the lock held.
        if thread::kernel(&mut guard).wake_all(unsafe { &mut *waiters }) > 0 {
            thread::reschedule_unless_isr();
        }
    }
}

impl Default for CondVar {
    fn default() -> Self {
        Self::new()
    }
}
