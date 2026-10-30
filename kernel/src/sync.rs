//! Semaphores and mutexes.

use crate::lock::{KCell, KernelGuard};
use crate::time::Timeout;

#[cfg(CONFIG_MULTITHREADING)]
pub use crate::thread::WaitError;

#[cfg(not(CONFIG_MULTITHREADING))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WaitError {
    WouldBlock,
    TimedOut,
}

/// A counting semaphore. `give` is safe from interrupt handlers.
#[cfg(CONFIG_MULTITHREADING)]
pub struct Semaphore {
    count: KCell<u32>,
    limit: u32,
    waiters: KCell<crate::thread::WaitList>,
}

#[cfg(CONFIG_MULTITHREADING)]
impl Semaphore {
    pub const fn new(initial: u32, limit: u32) -> Self {
        Self {
            count: KCell::new(initial),
            limit,
            waiters: KCell::new(crate::thread::WaitList::new()),
        }
    }

    /// Takes a unit, waiting up to `timeout` for one to be available.
    pub fn take(&'static self, timeout: Timeout) -> Result<(), WaitError> {
        let mut guard = KernelGuard::lock();
        let count = self.count.get(&mut guard.token);
        if *count > 0 {
            *count -= 1;
            return Ok(());
        }
        crate::thread::wait(guard, &self.waiters, timeout)
    }

    /// Returns a unit, or hands it directly to the most urgent waiter.
    pub fn give(&'static self) {
        let mut guard = KernelGuard::lock();
        let waiters = self.waiters.get(&mut guard.token) as *mut crate::thread::WaitList;
        let k = crate::thread::kernel(&mut guard);
        // SAFETY: `waiters` came from a live KCell and the lock is still held.
        if k.wake_one(unsafe { &mut *waiters }).is_some() {
            crate::thread::reschedule_unless_isr();
            return;
        }
        let count = self.count.get(&mut guard.token);
        if *count < self.limit {
            *count += 1;
        }
    }

    pub fn count(&'static self) -> u32 {
        let mut guard = KernelGuard::lock();
        *self.count.get(&mut guard.token)
    }
}

/// A counting semaphore, polled in single-threaded mode.
#[cfg(not(CONFIG_MULTITHREADING))]
pub struct Semaphore {
    count: KCell<u32>,
    limit: u32,
}

#[cfg(not(CONFIG_MULTITHREADING))]
impl Semaphore {
    pub const fn new(initial: u32, limit: u32) -> Self {
        Self {
            count: KCell::new(initial),
            limit,
        }
    }

    /// Takes a unit, waiting for an interrupt to give one if necessary.
    pub fn take(&'static self, timeout: Timeout) -> Result<(), WaitError> {
        use crate::{Arch, Cpu};
        use hermes_drivers::timer::{SysTimer, Timer};
        let deadline = match timeout {
            Timeout::Ticks(ticks) => Some(crate::time::now() + ticks),
            _ => None,
        };
        loop {
            let mut guard = KernelGuard::lock();
            let count = self.count.get(&mut guard.token);
            if *count > 0 {
                *count -= 1;
                return Ok(());
            }
            match (timeout, deadline) {
                (Timeout::NoWait, _) => return Err(WaitError::WouldBlock),
                (_, Some(deadline)) if SysTimer::now() >= deadline => return Err(WaitError::TimedOut),
                (_, Some(deadline)) => SysTimer::set_alarm(deadline),
                _ => {}
            }
            Cpu::idle_wait();
        }
    }

    pub fn give(&'static self) {
        let mut guard = KernelGuard::lock();
        let count = self.count.get(&mut guard.token);
        if *count < self.limit {
            *count += 1;
        }
    }

    pub fn count(&'static self) -> u32 {
        let mut guard = KernelGuard::lock();
        *self.count.get(&mut guard.token)
    }
}

/// Why a mutex operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MutexError {
    Wait(WaitError),
    NotOwner,
}

#[cfg(CONFIG_MULTITHREADING)]
pub use mutex::Mutex;

#[cfg(CONFIG_MULTITHREADING)]
mod mutex {
    use super::*;
    use crate::thread::{self, WaitList};
    use hermes_kcore::ThreadId;

    struct Inner {
        owner: Option<ThreadId>,
        depth: u32,
    }

    /// A recursive mutex with priority inheritance: while a thread holds it, it runs
    /// at the priority of its most urgent waiter. Inheritance isn't transitive
    /// through a chain of mutexes in this version.
    pub struct Mutex {
        inner: KCell<Inner>,
        waiters: KCell<WaitList>,
    }

    impl Mutex {
        pub const fn new() -> Self {
            Self {
                inner: KCell::new(Inner { owner: None, depth: 0 }),
                waiters: KCell::new(WaitList::new()),
            }
        }

        pub fn lock(&'static self, timeout: Timeout) -> Result<(), MutexError> {
            let mut guard = KernelGuard::lock();
            let me = thread::kernel(&mut guard).current();
            let inner = self.inner.get(&mut guard.token);
            match inner.owner {
                None => {
                    inner.owner = Some(me);
                    inner.depth = 1;
                    thread::kernel(&mut guard).mutex_acquired(me);
                    return Ok(());
                }
                Some(owner) if owner == me => {
                    inner.depth += 1;
                    return Ok(());
                }
                Some(owner) if timeout != Timeout::NoWait => {
                    let k = thread::kernel(&mut guard);
                    let priority = k.priority_of(me);
                    k.boost(owner, priority);
                }
                Some(_) => {}
            }
            // Unlock hands the mutex straight to the woken waiter, so success here
            // means it's already ours.
            thread::wait(guard, &self.waiters, timeout).map_err(MutexError::Wait)
        }

        pub fn unlock(&'static self) -> Result<(), MutexError> {
            let mut guard = KernelGuard::lock();
            let me = thread::kernel(&mut guard).current();
            let inner = self.inner.get(&mut guard.token);
            if inner.owner != Some(me) {
                return Err(MutexError::NotOwner);
            }
            inner.depth -= 1;
            if inner.depth > 0 {
                return Ok(());
            }
            inner.owner = None;
            thread::kernel(&mut guard).mutex_released(me);

            let waiters = self.waiters.get(&mut guard.token) as *mut WaitList;
            let k = thread::kernel(&mut guard);
            // SAFETY: `waiters` came from a live KCell and the lock is still held.
            if let Some(next) = k.wake_one(unsafe { &mut *waiters }) {
                k.mutex_acquired(next);
                let inner = self.inner.get(&mut guard.token);
                inner.owner = Some(next);
                inner.depth = 1;
            }
            thread::reschedule_unless_isr();
            Ok(())
        }
    }

    impl Default for Mutex {
        fn default() -> Self {
            Self::new()
        }
    }
}
