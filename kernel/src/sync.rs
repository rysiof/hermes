//! Everything threads and interrupt handlers use to coordinate. Semaphores and mutexes are here,
//! and the rest have a file each.
//!
//! Without threads, what's left of these is a loop, waiting for an interrupt to make the difference
//! each is looking for. Those that only mean something between threads aren't there at all.

#[cfg(CONFIG_MULTITHREADING)]
mod barrier;
#[cfg(CONFIG_MULTITHREADING)]
mod condvar;
mod event;
mod fifo;
mod futex;
#[cfg(CONFIG_MULTITHREADING)]
mod locked;
#[cfg(CONFIG_MULTITHREADING)]
mod mailbox;
mod msgq;
mod pipe;
#[cfg(CONFIG_MULTITHREADING)]
mod rwlock;
mod slab;
mod spin;
#[cfg(CONFIG_MULTITHREADING)]
mod timer;

#[cfg(CONFIG_MULTITHREADING)]
pub use barrier::{Barrier, BarrierRole};
#[cfg(CONFIG_MULTITHREADING)]
pub use condvar::CondVar;
pub use event::{Event, Mode as EventMode};
pub use fifo::{Fifo, Item, ItemCell, Lifo};
#[cfg(all(CONFIG_MULTITHREADING, CONFIG_USERSPACE))]
pub(crate) use futex::thread_killed as futex_thread_killed;
pub use futex::{Futex, FutexError, WAKE_ALL};
#[cfg(CONFIG_USERSPACE)]
pub(crate) use futex::{wait_from_user as futex_wait_from_user, wake_from_user as futex_wake_from_user};
#[cfg(all(CONFIG_MULTITHREADING, CONFIG_SPI_PL022_INTERRUPT))]
pub(crate) use futex::{wait_word, wake_word};
#[cfg(CONFIG_MULTITHREADING)]
pub use locked::{Locked, LockedGuard};
#[cfg(CONFIG_MULTITHREADING)]
pub use mailbox::{Delivered, Envelope, Mailbox, MailboxFull, Pending, Received};
#[cfg(CONFIG_USERSPACE)]
pub use msgq::Pod;
#[cfg(CONFIG_USERSPACE)]
pub(crate) use msgq::UserQueue;
pub use msgq::{MsgQueue, Queue, Stack};
pub use pipe::Pipe;
#[cfg(CONFIG_MULTITHREADING)]
pub use rwlock::{RwLock, RwReadGuard, RwWriteGuard};
pub use slab::{MemSlab, SlabBox};
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) use spin::assert_none_held as assert_no_spinlock_held;
#[cfg(all(CONFIG_SMP, CONFIG_MULTITHREADING))]
pub(crate) use spin::held_here as spinlocks_held_here;
pub use spin::{SpinGuard, SpinLock};
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) use timer::expired as timer_expired;
#[cfg(CONFIG_MULTITHREADING)]
pub use timer::{Timer, TimerError};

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

/// What's left of blocking with no threads: trying, and waiting for an interrupt to change something
/// between tries. `attempt` runs with the lock held.
#[cfg(not(CONFIG_MULTITHREADING))]
pub(crate) fn poll<R>(
    timeout: Timeout,
    mut attempt: impl FnMut(&mut KernelGuard) -> Option<R>,
) -> Result<R, WaitError> {
    use crate::{Arch, Cpu};
    use hermes_drivers::timer::{SysTimer, Timer};
    assert!(
        timeout == Timeout::NoWait || !crate::irq::in_isr(),
        "blocking call in an interrupt handler"
    );
    let deadline = match timeout {
        Timeout::Ticks(ticks) => Some(crate::time::now().saturating_add(ticks)),
        _ => None,
    };
    loop {
        let mut guard = KernelGuard::lock();
        if let Some(result) = attempt(&mut guard) {
            return Ok(result);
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
        #[cfg(CONFIG_TRACING_CTF)]
        crate::tracing::sem_take_enter(crate::tracing::object(self), timeout);
        let result = self.take_untraced(timeout);
        #[cfg(CONFIG_TRACING_CTF)]
        crate::tracing::sem_take_exit(crate::tracing::object(self), timeout, wait_errno(result));
        result
    }

    fn take_untraced(&'static self, timeout: Timeout) -> Result<(), WaitError> {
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
        #[cfg(CONFIG_TRACING_CTF)]
        crate::tracing::sem_give_enter(crate::tracing::object(self));
        self.give_untraced();
        #[cfg(CONFIG_TRACING_CTF)]
        crate::tracing::sem_give_exit(crate::tracing::object(self));
    }

    fn give_untraced(&'static self) {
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
        #[cfg(CONFIG_POLL)]
        if *count > 0 {
            crate::poll::notify(&mut guard, core::ptr::from_ref(self) as usize, 1);
        }
    }

    pub fn count(&'static self) -> u32 {
        let mut guard = KernelGuard::lock();
        *self.count.get(&mut guard.token)
    }
}

/// What Zephyr's call would have returned, for a trace.
#[cfg(all(CONFIG_TRACING_CTF, CONFIG_MULTITHREADING))]
fn wait_errno(result: Result<(), WaitError>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(WaitError::WouldBlock) => hermes_kcore::ctf::EBUSY,
        Err(WaitError::TimedOut) => hermes_kcore::ctf::EAGAIN,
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

#[cfg(CONFIG_POLL)]
impl Semaphore {
    pub(crate) fn has_units(&'static self, token: &mut crate::lock::Token) -> bool {
        *self.count.get(token) > 0
    }
}

/// Why a mutex operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MutexError {
    Wait(WaitError),
    NotOwner,
    /// A [`Locked`] taken twice, or a recursive hold on a mutex given to a [`CondVar`].
    Recursive,
    /// Waiting would never end, as whoever has it is waiting for something this thread holds, perhaps
    /// by way of others. Only with `CONFIG_MUTEX_DEADLOCK_DETECT`, and without a timeout of `NoWait`.
    Deadlock,
}

#[cfg(CONFIG_MULTITHREADING)]
pub use mutex::Mutex;
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) use mutex::base_priority_changed as mutex_base_priority_changed;
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) use mutex::waiter_left as mutex_waiter_left;

#[cfg(CONFIG_MULTITHREADING)]
mod mutex {
    /// A thread's own priority has been changed: it may need to keep something higher, or not any more.
    pub(crate) fn base_priority_changed(guard: &mut KernelGuard, thread: ThreadId) {
        pi::propagate(&mut Graph(guard), thread);
    }

    use super::*;
    use crate::thread::{self, WaitData, WaitList};
    use hermes_kcore::sync::pi::{self, LockGraph};
    use hermes_kcore::{Priority, ThreadId};

    /// What Zephyr's call would have returned, for a trace.
    #[cfg(CONFIG_TRACING_CTF)]
    fn mutex_errno(result: Result<(), MutexError>) -> i32 {
        use hermes_kcore::ctf;
        match result {
            Ok(()) => 0,
            Err(MutexError::Wait(WaitError::WouldBlock)) => ctf::EBUSY,
            Err(MutexError::Wait(WaitError::TimedOut)) => ctf::EAGAIN,
            Err(MutexError::NotOwner) => ctf::EPERM,
            Err(MutexError::Recursive | MutexError::Deadlock) => ctf::EINVAL,
        }
    }

    struct Inner {
        owner: Option<ThreadId>,
        depth: u32,
        /// The next mutex held by the same owner.
        next_held: Option<&'static Mutex>,
    }

    /// A recursive mutex with priority inheritance: while a thread holds it, it runs at the priority
    /// of its most urgent waiter, or above if that thread inherits from others in turn. A thread
    /// that leaves the wait, or a release, takes away just what was owed to it.
    pub struct Mutex {
        inner: KCell<Inner>,
        waiters: KCell<WaitList>,
    }

    /// The kernel's threads and mutexes, as the inheritance rules see them.
    struct Graph<'a>(&'a mut KernelGuard);

    impl LockGraph for Graph<'_> {
        type Lock = &'static Mutex;

        fn base_priority(&mut self, thread: ThreadId) -> Priority {
            thread::kernel(self.0).base_priority(thread)
        }

        fn effective_priority(&mut self, thread: ThreadId) -> Priority {
            thread::kernel(self.0).priority_of(thread)
        }

        fn set_effective_priority(&mut self, thread: ThreadId, priority: Priority) {
            thread::kernel(self.0).set_priority(thread, priority);
        }

        fn first_held(&mut self, thread: ThreadId) -> Option<Self::Lock> {
            thread::kernel(self.0).held_mutex(thread)
        }

        fn next_held(&mut self, lock: Self::Lock) -> Option<Self::Lock> {
            lock.inner.get(&mut self.0.token).next_held
        }

        fn top_waiter(&mut self, lock: Self::Lock) -> Option<Priority> {
            let waiters = lock.waiters.get(&mut self.0.token) as *const WaitList;
            let k = thread::kernel(self.0);
            // SAFETY: from a live KCell, with the lock held.
            k.first_waiter(unsafe { &*waiters }).map(|top| k.priority_of(top))
        }

        fn blocked_on(&mut self, thread: ThreadId) -> Option<Self::Lock> {
            thread::kernel(self.0).blocked_on(thread)
        }

        fn owner(&mut self, lock: Self::Lock) -> Option<ThreadId> {
            lock.inner.get(&mut self.0.token).owner
        }
    }

    /// A thread stopped waiting for this mutex, other than by being given it.
    pub(crate) fn waiter_left(guard: &mut KernelGuard, mutex: &'static Mutex) {
        if let Some(owner) = mutex.inner.get(&mut guard.token).owner {
            pi::propagate(&mut Graph(guard), owner);
        }
    }

    impl Mutex {
        pub const fn new() -> Self {
            Self {
                inner: KCell::new(Inner {
                    owner: None,
                    depth: 0,
                    next_held: None,
                }),
                waiters: KCell::new(WaitList::new()),
            }
        }

        /// True if a thread has it. For an interrupt handler, which can't wait for it to be free,
        /// but which nothing can take it from while it runs. The guard shows the answer's
        /// only good until this returns, unless the caller is such a handler.
        #[cfg(CONFIG_ZBUS)]
        pub(crate) fn is_held(&'static self, mut guard: KernelGuard) -> bool {
            self.inner.get(&mut guard.token).owner.is_some()
        }

        /// The thread that has it, as of when this was asked.
        pub fn holder(&'static self) -> Option<ThreadId> {
            let mut guard = KernelGuard::lock();
            self.inner.get(&mut guard.token).owner
        }

        /// Lets go of whatever a thread that will never run again was holding, so that those waiting
        /// aren't left waiting for good.
        #[cfg(any(CONFIG_USERSPACE, CONFIG_SMP, CONFIG_WORKQUEUE_WORK_TIMEOUT))]
        pub(crate) fn release_all_held(guard: &mut KernelGuard, thread: ThreadId) {
            while let Some(mutex) = thread::kernel(guard).held_mutex(thread) {
                mutex.inner.get(&mut guard.token).depth = 0;
                mutex.release(guard, thread);
            }
        }

        fn take(&'static self, guard: &mut KernelGuard, thread: ThreadId) {
            let k = thread::kernel(guard);
            let next_held = k.held_mutex(thread);
            k.set_held_mutex(thread, Some(self));
            let inner = self.inner.get(&mut guard.token);
            inner.owner = Some(thread);
            inner.depth = 1;
            inner.next_held = next_held;
        }

        fn remove_from_held(&'static self, guard: &mut KernelGuard, owner: ThreadId) {
            let after_this = self.inner.get(&mut guard.token).next_held.take();
            let first = thread::kernel(guard).held_mutex(owner);
            if first.is_some_and(|first| core::ptr::eq(first, self)) {
                thread::kernel(guard).set_held_mutex(owner, after_this);
                return;
            }
            let mut cursor = first;
            while let Some(held) = cursor {
                let inner = held.inner.get(&mut guard.token);
                if inner.next_held.is_some_and(|next| core::ptr::eq(next, self)) {
                    inner.next_held = after_this;
                    return;
                }
                cursor = inner.next_held;
            }
            unreachable!("a mutex's owner holds it");
        }

        pub fn lock(&'static self, timeout: Timeout) -> Result<(), MutexError> {
            #[cfg(CONFIG_TRACING_CTF)]
            crate::tracing::mutex_lock_enter(crate::tracing::object(self), timeout);
            let result = self.lock_untraced(timeout);
            #[cfg(CONFIG_TRACING_CTF)]
            crate::tracing::mutex_lock_exit(crate::tracing::object(self), timeout, mutex_errno(result));
            result
        }

        fn lock_untraced(&'static self, timeout: Timeout) -> Result<(), MutexError> {
            let mut guard = KernelGuard::lock();
            let me = thread::kernel(&mut guard).current();
            if self.inner.get(&mut guard.token).owner == Some(me) {
                self.inner.get(&mut guard.token).depth += 1;
                return Ok(());
            }
            self.lock_unowned(guard, me, timeout)
        }

        /// As [`Mutex::lock`], except that this thread already holding it is an error.
        pub(crate) fn lock_once(&'static self, timeout: Timeout) -> Result<(), MutexError> {
            let mut guard = KernelGuard::lock();
            let me = thread::kernel(&mut guard).current();
            if self.inner.get(&mut guard.token).owner == Some(me) {
                return Err(MutexError::Recursive);
            }
            self.lock_unowned(guard, me, timeout)
        }

        /// Gets a mutex that this thread doesn't hold.
        fn lock_unowned(
            &'static self,
            mut guard: KernelGuard,
            me: ThreadId,
            timeout: Timeout,
        ) -> Result<(), MutexError> {
            #[cfg(CONFIG_ASSERT)]
            assert!(
                !crate::irq::in_isr(),
                "a mutex belongs to a thread, not an interrupt handler"
            );
            let Some(owner) = self.inner.get(&mut guard.token).owner else {
                self.take(&mut guard, me);
                return Ok(());
            };
            #[cfg(CONFIG_MUTEX_DEADLOCK_DETECT)]
            if timeout != Timeout::NoWait
                && pi::would_deadlock(&mut Graph(&mut guard), me, self, hermes_config::MAX_THREADS as usize)
            {
                return Err(MutexError::Deadlock);
            }
            // Unlock hands the mutex straight to the woken waiter, so success here means it's
            // already ours. The owner inherits as soon as this thread is on the list, since that's
            // what it looks at, and before giving up the CPU, or it could run at the old priority.
            thread::wait_then(guard, &self.waiters, timeout, WaitData::NONE, |guard| {
                thread::kernel(guard).set_blocked_on(me, self);
                pi::propagate(&mut Graph(guard), owner);
            })
            .map(|_| ())
            .map_err(MutexError::Wait)
        }

        pub fn unlock(&'static self) -> Result<(), MutexError> {
            #[cfg(CONFIG_TRACING_CTF)]
            crate::tracing::mutex_unlock_enter(crate::tracing::object(self));
            let result = self.unlock_untraced();
            #[cfg(CONFIG_TRACING_CTF)]
            crate::tracing::mutex_unlock_exit(crate::tracing::object(self), mutex_errno(result));
            result
        }

        fn unlock_untraced(&'static self) -> Result<(), MutexError> {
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
            self.release(&mut guard, me);
            thread::reschedule_unless_isr();
            Ok(())
        }

        /// Gives up a hold on this mutex, to the most urgent waiter if there is one. Doesn't
        /// switch: the caller has more to do, or will do that itself.
        fn release(&'static self, guard: &mut KernelGuard, me: ThreadId) {
            self.remove_from_held(guard, me);
            self.inner.get(&mut guard.token).owner = None;
            let waiters = self.waiters.get(&mut guard.token) as *mut WaitList;
            // SAFETY: from a live KCell, and the lock is still held.
            if let Some(next) = thread::kernel(guard).wake_one(unsafe { &mut *waiters }) {
                self.take(guard, next);
                // It's left waiters behind it, whose priority it now has to carry.
                pi::propagate(&mut Graph(guard), next);
            }
            pi::propagate(&mut Graph(guard), me);
        }

        /// Lets go of the mutex for a [`CondVar`], the last thing before it blocks. Waiting with it
        /// held recursively couldn't let anyone else in, so that's refused.
        pub(crate) fn release_all_for_wait(&'static self, guard: &mut KernelGuard) -> Result<(), MutexError> {
            let me = thread::kernel(guard).current();
            let inner = self.inner.get(&mut guard.token);
            if inner.owner != Some(me) {
                return Err(MutexError::NotOwner);
            }
            if inner.depth > 1 {
                return Err(MutexError::Recursive);
            }
            inner.depth = 0;
            self.release(guard, me);
            Ok(())
        }
    }

    impl Default for Mutex {
        fn default() -> Self {
            Self::new()
        }
    }
}
