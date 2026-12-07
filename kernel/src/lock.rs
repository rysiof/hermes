//! The kernel lock: masks interrupts, and is the only way to reach kernel state. With several CPUs it
//! spins as well, and it's one lock for everything in the kernel: see §7.25 of the design.

use crate::{Arch, Cpu};
use core::cell::UnsafeCell;
use core::marker::PhantomData;

/// Proof that the kernel lock is held. Holding it is what makes [`KCell`] sound.
pub struct Token(PhantomData<*mut ()>);

/// An RAII critical section.
pub struct KernelGuard {
    key: <Cpu as Arch>::IrqKey,
    pub token: Token,
}

impl KernelGuard {
    pub fn lock() -> Self {
        let key = Cpu::irq_lock();
        #[cfg(CONFIG_SMP)]
        let outermost = smp::acquire();
        #[allow(unused_mut)]
        let mut guard = Self {
            key,
            token: Token(PhantomData),
        };
        // Another CPU can have ended this thread while it waited for the lock, with interrupts masked, so
        // before the interrupt that says so: it mustn't go on to act on itself, as it's off every queue.
        #[cfg(all(CONFIG_SMP, CONFIG_MULTITHREADING))]
        if outermost {
            crate::thread::leave_if_ended(&mut guard);
        }
        guard
    }
}

impl Drop for KernelGuard {
    fn drop(&mut self) {
        #[cfg(CONFIG_SMP)]
        smp::release(&mut self.token);
        Cpu::irq_unlock(self.key);
    }
}

#[cfg(CONFIG_SMP)]
pub(crate) use smp::{depth_on_this_cpu, finish_first_switch, set_depth_on_this_cpu};

#[cfg(CONFIG_SMP)]
mod smp {
    use super::Token;
    use crate::thread::CPUS;
    use crate::{Arch, Cpu};
    use core::marker::PhantomData;
    use core::sync::atomic::{AtomicU32, Ordering};

    #[cfg(not(CONFIG_TICKET_SPINLOCKS))]
    static LOCK: hermes_kcore::spin::TestAndSet = hermes_kcore::spin::TestAndSet::new();
    #[cfg(CONFIG_TICKET_SPINLOCKS)]
    static LOCK: hermes_kcore::spin::Ticket = hermes_kcore::spin::Ticket::new();

    /// How many guards are held on each CPU. Kernel code takes the lock inside itself all the time, as
    /// masking interrupts always could. Only a CPU's own number is ever used by that CPU, with interrupts
    /// masked, so nothing here needs ordering. A switch hands this on, and holds the lock meanwhile.
    static DEPTH: [AtomicU32; CPUS] = [const { AtomicU32::new(0) }; CPUS];

    /// Takes the lock, or one more hold of it. True if this CPU didn't have it already.
    pub fn acquire() -> bool {
        let depth = &DEPTH[Cpu::cpu_id()];
        let held = depth.load(Ordering::Relaxed);
        if held == 0 {
            LOCK.lock_with(crate::smp::while_spinning);
        }
        depth.store(held + 1, Ordering::Relaxed);
        held == 0
    }

    pub fn release(token: &mut Token) {
        let depth = &DEPTH[Cpu::cpu_id()];
        let held = depth.load(Ordering::Relaxed);
        if held == 1 {
            crate::thread::before_unlock(token);
            LOCK.unlock();
        }
        depth.store(held - 1, Ordering::Relaxed);
    }

    pub fn depth_on_this_cpu() -> u32 {
        DEPTH[Cpu::cpu_id()].load(Ordering::Relaxed)
    }

    pub fn set_depth_on_this_cpu(held: u32) {
        DEPTH[Cpu::cpu_id()].store(held, Ordering::Relaxed);
    }

    /// A new thread has just been switched to, with the lock held for it, and no guard to let it go.
    pub fn finish_first_switch() {
        // Interrupts were on when this started, so one could have been in here since. It looks like a
        // guard held by this thread, as it is, and that's what the depth says.
        let key = Cpu::irq_lock();
        release(&mut Token(PhantomData));
        Cpu::irq_unlock(key);
    }
}

/// Kernel state embedded in a user-declared static, reachable only under the lock.
pub struct KCell<T>(UnsafeCell<T>);

// SAFETY: access requires a `Token`, which exists only while interrupts are masked and, with several
// CPUs, the kernel lock is held, and the `&mut Token` borrow keeps openings exclusive.
unsafe impl<T: Send> Sync for KCell<T> {}

impl<T> KCell<T> {
    pub const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    pub fn get<'a>(&'a self, _token: &'a mut Token) -> &'a mut T {
        // SAFETY: see the Sync impl above.
        unsafe { &mut *self.0.get() }
    }
}
