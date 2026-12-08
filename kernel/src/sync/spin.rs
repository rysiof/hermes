//! Spinlocks: for the shortest critical sections, and for data shared with interrupt handlers.

use crate::{Arch, Cpu};
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
#[cfg(not(CONFIG_TICKET_SPINLOCKS))]
use core::sync::atomic::AtomicBool;
#[cfg(CONFIG_ASSERT)]
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
#[cfg(CONFIG_TICKET_SPINLOCKS)]
use hermes_kcore::spin::Ticket;

/// How many spinlocks each CPU holds: always counted, as a thread ended from another CPU mustn't be
/// switched away for good while it holds one (see `thread::leave_if_ended`).
static HELD: [AtomicU32; hermes_config::MP_MAX_NUM_CPUS as usize] =
    [const { AtomicU32::new(0) }; hermes_config::MP_MAX_NUM_CPUS as usize];

fn held() -> &'static AtomicU32 {
    &HELD[Cpu::cpu_id()]
}

/// How many spinlocks this CPU holds. With interrupts masked, or the answer could be another CPU's.
#[cfg(all(CONFIG_SMP, CONFIG_MULTITHREADING))]
pub(crate) fn held_here() -> u32 {
    held().load(Ordering::Relaxed)
}

/// What a holder is known by in a lock, which is never zero. A lock masks interrupts on its CPU,
/// so that's all that can be holding it from here: nothing else on this CPU can run until it's
/// released. That's its number, plus one.
#[cfg(CONFIG_ASSERT)]
fn holder_tag() -> usize {
    Cpu::cpu_id() + 1
}

/// Data protected by masking interrupts and, on a machine with several CPUs, by spinning.
///
/// On one CPU the flag can never be found set unless this CPU set it, as nothing else can run
/// while it's held, so nothing here actually spins, and contention is always a deadlock. With
/// several, it's a real spin, and [`holder_tag`] tells them apart. `CONFIG_TICKET_SPINLOCKS` has
/// them get the lock in the order they asked for it.
///
/// Don't take the kernel's own lock in the other order, from the kernel: nothing in it takes one of
/// these, so that's up to what's using them.
///
/// Don't block while holding one. With `CONFIG_ASSERT`, trying to is a panic, as is locking a
/// lock this CPU already holds, and letting go of two in any but the reverse order.
pub struct SpinLock<T> {
    #[cfg(not(CONFIG_TICKET_SPINLOCKS))]
    locked: AtomicBool,
    #[cfg(CONFIG_TICKET_SPINLOCKS)]
    ticket: Ticket,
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
            #[cfg(not(CONFIG_TICKET_SPINLOCKS))]
            locked: AtomicBool::new(false),
            #[cfg(CONFIG_TICKET_SPINLOCKS)]
            ticket: Ticket::new(),
            #[cfg(CONFIG_ASSERT)]
            holder: AtomicUsize::new(0),
            value: UnsafeCell::new(value),
        }
    }

    /// Masks interrupts, and takes the lock once it's free.
    #[cfg(not(CONFIG_TICKET_SPINLOCKS))]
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
            #[cfg(CONFIG_SMP)]
            crate::smp::while_spinning();
            core::hint::spin_loop();
        }
        self.guard(key)
    }

    /// Masks interrupts, and takes the lock when its turn comes.
    #[cfg(CONFIG_TICKET_SPINLOCKS)]
    pub fn lock(&self) -> SpinGuard<'_, T> {
        let key = Cpu::irq_lock();
        // Once it's in the queue it's going to wait for itself, so this is the only place to look.
        #[cfg(CONFIG_ASSERT)]
        assert!(
            self.holder.load(Ordering::Relaxed) != holder_tag(),
            "spinlock locked again by its holder, which would be a deadlock"
        );
        self.ticket.lock_with(crate::smp::while_spinning);
        self.guard(key)
    }

    /// Takes the lock if it's free. Finding it held, even by this CPU, isn't an error here.
    pub fn try_lock(&self) -> Option<SpinGuard<'_, T>> {
        let key = Cpu::irq_lock();
        #[cfg(not(CONFIG_TICKET_SPINLOCKS))]
        let taken = self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok();
        #[cfg(CONFIG_TICKET_SPINLOCKS)]
        let taken = self.ticket.try_lock();
        if taken {
            Some(self.guard(key))
        } else {
            Cpu::irq_unlock(key);
            None
        }
    }

    fn guard(&self, key: <Cpu as Arch>::IrqKey) -> SpinGuard<'_, T> {
        #[cfg(CONFIG_ASSERT)]
        self.holder.store(holder_tag(), Ordering::Relaxed);
        #[cfg_attr(not(CONFIG_ASSERT), allow(unused_variables))]
        let depth = held().fetch_add(1, Ordering::Relaxed) + 1;
        SpinGuard {
            lock: self,
            key,
            #[cfg(CONFIG_ASSERT)]
            depth,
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
        #[cfg_attr(not(CONFIG_ASSERT), allow(unused_variables))]
        let was_held = held().fetch_sub(1, Ordering::Relaxed);
        #[cfg(CONFIG_ASSERT)]
        {
            // Each guard's key holds the state from before it, so going out of order would turn
            // interrupts back on while a lock taken later was still held.
            assert!(was_held == self.depth, "spinlocks released out of order");
            self.lock.holder.store(0, Ordering::Relaxed);
        }
        #[cfg(not(CONFIG_TICKET_SPINLOCKS))]
        self.lock.locked.store(false, Ordering::Release);
        #[cfg(CONFIG_TICKET_SPINLOCKS)]
        self.lock.ticket.unlock();
        Cpu::irq_unlock(self.key);
    }
}

/// Blocking under a spinlock would take the lock, and masked interrupts, to another thread.
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) fn assert_none_held() {
    #[cfg(CONFIG_ASSERT)]
    {
        // As in `irq::in_isr`: if none are held, this thread could be moved in the middle of looking.
        #[cfg(CONFIG_SMP)]
        let key = Cpu::irq_lock();
        let none_held = held().load(Ordering::Relaxed) == 0;
        #[cfg(CONFIG_SMP)]
        Cpu::irq_unlock(key);
        assert!(none_held, "blocking with a spinlock held");
    }
}
