//! The kernel lock: masks interrupts, and is the only way to reach kernel state.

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
        Self {
            key: Cpu::irq_lock(),
            token: Token(PhantomData),
        }
    }
}

impl Drop for KernelGuard {
    fn drop(&mut self) {
        Cpu::irq_unlock(self.key);
    }
}

/// Kernel state embedded in a user-declared static, reachable only under the lock.
pub struct KCell<T>(UnsafeCell<T>);

// SAFETY: access requires a `Token`, which exists only while interrupts are masked
// on the single CPU, and the `&mut Token` borrow keeps openings exclusive.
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
