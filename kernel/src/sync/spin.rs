//! Spinlocks: for the shortest critical sections, and for data shared with interrupt handlers.

use crate::{Arch, Cpu};
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(CONFIG_ASSERT)]
use core::sync::atomic::{AtomicU32, AtomicUsize};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

/// How many spinlocks this CPU holds. One per CPU, when there's more than one.
#[cfg(CONFIG_ASSERT)]
static HELD: AtomicU32 = AtomicU32::new(0);

/// What a holder is known by in a lock, which is never zero. A lock masks interrupts on its CPU,
/// so that's all that can be holding it from here: nothing else on this CPU can run until it's
/// released. With several CPUs, this would be the CPU's number plus one.
#[cfg(CONFIG_ASSERT)]
fn holder_tag() -> usize {
    1
}

/// Data protected by masking interrupts and, on a machine with several CPUs, by spinning.
///
/// On one CPU the flag can never be found set unless this CPU set it, as nothing else can run
/// while it's held, so nothing here actually spins, and contention is always a deadlock. It's kept
/// so that the code is what SMP needs: the spin below is a real one, and other CPUs waiting in it
/// is only a matter of [`holder_tag`] telling them apart.
///
/// Don't block while holding one. With `CONFIG_ASSERT`, trying to is a panic, as is locking a
/// lock this CPU already holds, and letting go of two in any but the reverse order.
pub struct SpinLock<T> {
    locked: AtomicBool,
    #[cfg(CONFIG_ASSERT)]
    holder: AtomicUsize,
    value: UnsafeCell<T>,
}

// SAFETY: the flag gives one holder at a time, and only a holder reaches the value. The value may
// be used from another thread than the one that put it there, so it has to be Send.
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            #[cfg(CONFIG_ASSERT)]
            holder: AtomicUsize::new(0),
            value: UnsafeCell::new(value),
        }
    }

    /// Masks interrupts, and takes the lock once it's free.
    pub fn lock(&self) -> SpinGuard<'_, T> {
        let key = Cpu::irq_lock();
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            #[cfg(CONFIG_ASSERT)]
            assert!(
                self.holder.load(Ordering::Relaxed) != holder_tag(),
                "spinlock locked again by its holder, which would be a deadlock"
            );
            core::hint::spin_loop();
        }
        self.guard(key)
    }

    /// Takes the lock if it's free. Finding it held, even by this CPU, isn't an error here.
    pub fn try_lock(&self) -> Option<SpinGuard<'_, T>> {
        let key = Cpu::irq_lock();
        if self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            Some(self.guard(key))
        } else {
            Cpu::irq_unlock(key);
            None
        }
    }

    fn guard(&self, key: <Cpu as Arch>::IrqKey) -> SpinGuard<'_, T> {
        #[cfg(CONFIG_ASSERT)]
        self.holder.store(holder_tag(), Ordering::Relaxed);
        SpinGuard {
            lock: self,
            key,
            #[cfg(CONFIG_ASSERT)]
            depth: HELD.fetch_add(1, Ordering::Relaxed) + 1,
            not_send: PhantomData,
        }
    }

    /// The value, for code that has the only reference anyway.
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

/// A held [`SpinLock`], with interrupts masked until it goes. Staying on one CPU is what makes
/// restoring its interrupt state correct, so it can't be sent elsewhere.
pub struct SpinGuard<'a, T> {
    lock: &'a SpinLock<T>,
    key: <Cpu as Arch>::IrqKey,
    #[cfg(CONFIG_ASSERT)]
    depth: u32,
    not_send: PhantomData<*mut ()>,
}

impl<T> Deref for SpinGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard is proof of holding the lock.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SpinGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard is proof of holding the lock, and is itself borrowed exclusively.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinGuard<'_, T> {
    fn drop(&mut self) {
        #[cfg(CONFIG_ASSERT)]
        {
            // Each guard's key holds the state from before it, so going out of order would turn
            // interrupts back on while a lock taken later was still held.
            let held = HELD.fetch_sub(1, Ordering::Relaxed);
            assert!(held == self.depth, "spinlocks released out of order");
            self.lock.holder.store(0, Ordering::Relaxed);
        }
        self.lock.locked.store(false, Ordering::Release);
        Cpu::irq_unlock(self.key);
    }
}

/// Blocking under a spinlock would take the lock, and masked interrupts, to another thread.
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) fn assert_none_held() {
    #[cfg(CONFIG_ASSERT)]
    assert!(HELD.load(Ordering::Relaxed) == 0, "blocking with a spinlock held");
}
