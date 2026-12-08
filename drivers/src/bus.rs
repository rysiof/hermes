//! What several classes of driver need: a way into registers, and two ways of sharing a device.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use hermes_arch::Cpu;
use hermes_arch_api::Arch;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::device::Device;
use hermes_kcore::regs::Regs;

unsafe extern "Rust" {
    /// Lets something else run for a while, as a bus is in use. False if the caller can't wait.
    safe fn hermes_bus_wait() -> bool;
    /// Spins for at least that many microseconds, as Zephyr's `k_busy_wait`, anywhere.
    safe fn hermes_driver_busy_wait_us(us: u32);
    /// A device by its devicetree path. Drivers are below the kernel's list of them, so they ask.
    safe fn hermes_device_at_path(path: &str) -> Option<&'static Device>;
}

/// Spins for at least `us` microseconds on the system timer, without giving up the CPU: from a handler too.
pub fn busy_wait_us(us: u32) {
    hermes_driver_busy_wait_us(us);
}

/// Registers in memory.
#[derive(Clone, Copy)]
pub struct Mmio(pub usize);

impl Regs for Mmio {
    fn read(&mut self, offset: usize) -> u32 {
        // SAFETY: drivers make these from their device's `reg` in the devicetree, and logic only
        // uses offsets of that device.
        unsafe { ((self.0 + offset) as *const u32).read_volatile() }
    }

    fn write(&mut self, offset: usize, value: u32) {
        // SAFETY: as in `read`.
        unsafe { ((self.0 + offset) as *mut u32).write_volatile(value) }
    }
}

/// For what's quick: everything else waits, interrupts included, so anything can use it at any time.
pub struct IrqCell<T> {
    value: UnsafeCell<T>,
    /// With several CPUs, masking interrupts only keeps out this one.
    #[cfg(CONFIG_SMP)]
    lock: hermes_kcore::spin::TestAndSet,
}

// SAFETY: what's inside is only reached through `with`, with interrupts masked and other CPUs kept out.
unsafe impl<T: Send> Sync for IrqCell<T> {}

impl<T> IrqCell<T> {
    pub const fn new(value: T) -> Self {
        Self {
            value: UnsafeCell::new(value),
            #[cfg(CONFIG_SMP)]
            lock: hermes_kcore::spin::TestAndSet::new(),
        }
    }

    /// `f` can't use this cell again, which would be a second reference to what's inside.
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let key = Cpu::irq_lock();
        #[cfg(CONFIG_SMP)]
        self.lock.lock();
        // SAFETY: with interrupts masked nothing else can run here, and no other CPU can be past the
        // lock. Callers don't reenter.
        let result = f(unsafe { &mut *self.value.get() });
        #[cfg(CONFIG_SMP)]
        self.lock.unlock();
        Cpu::irq_unlock(key);
        result
    }
}

/// For a whole bus transaction, which takes too long to hold interrupts off for. Whoever gets it wait
/// by sleeping for a tick at a time, which is simple, and doesn't lend the holder any priority.
pub struct BusLock<T> {
    held: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: a guard is the only way in, and there's only one of those at a time.
unsafe impl<T: Send> Sync for BusLock<T> {}

pub struct BusGuard<'a, T> {
    lock: &'a BusLock<T>,
}

impl<T> BusLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            held: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Takes it if nothing has it now.
    pub fn try_lock(&self) -> Option<BusGuard<'_, T>> {
        let free = self
            .held
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed);
        // Not `then_some`, which would make a guard either way, and dropping that lets go of the lock.
        if free.is_ok() {
            Some(BusGuard { lock: self })
        } else {
            None
        }
    }

    /// Waits for it. `None` means it's held and this caller can't wait, as in an interrupt handler.
    pub fn lock(&self) -> Option<BusGuard<'_, T>> {
        loop {
            if let Some(guard) = self.try_lock() {
                return Some(guard);
            }
            if !hermes_bus_wait() {
                return None;
            }
        }
    }
}

impl<T> Deref for BusGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: this guard is the only one, so nothing has a mutable reference.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for BusGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this guard is the only one, and it's borrowed mutably here.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for BusGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.held.store(false, Ordering::Release);
    }
}

/// A `'static` reference set once, during its device's `init`, for what can't be known until then.
pub struct SetOnce<T: 'static> {
    pointer: AtomicPtr<T>,
}

impl<T> SetOnce<T> {
    pub const fn new() -> Self {
        Self {
            pointer: AtomicPtr::new(core::ptr::null_mut()),
        }
    }

    pub fn set(&self, value: &'static T) {
        self.pointer.store((value as *const T).cast_mut(), Ordering::Release);
    }

    pub fn get(&self) -> Option<&'static T> {
        let pointer = self.pointer.load(Ordering::Acquire);
        // SAFETY: it only ever holds null, or a shared `'static` reference given to `set`.
        unsafe { pointer.as_ref() }
    }
}

impl<T> Default for SetOnce<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// The interface of the controller a device is on, which is the device's parent in the tree, and has
/// started first, as a parent's ordinal comes first.
pub fn parent_api<T: core::any::Any>(path: &str) -> Result<&'static T, i32> {
    const ENODEV: i32 = 19;
    let parent = hermes_device_at_path(path).ok_or(-ENODEV)?;
    if !parent.is_ready() {
        return Err(-ENODEV);
    }
    parent.api::<T>().ok_or(-ENODEV)
}

/// Something only one thread can have at a time, with no way to wait for it. Nothing below the
/// kernel can block, and spinning could wait for ever on a thread of lower priority that this one
/// is keeping from running, so one that finds it taken gets told so.
pub struct TryLock<T> {
    taken: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `taken` lets one thread at a time reach the value, and `T` can be sent between them.
unsafe impl<T: Send> Sync for TryLock<T> {}

impl<T> TryLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            taken: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    pub fn try_lock(&self) -> Option<Guard<'_, T>> {
        (!self.taken.swap(true, Ordering::Acquire)).then_some(Guard { lock: self })
    }
}

/// Having the lock.
pub struct Guard<'a, T> {
    lock: &'a TryLock<T>,
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: this guard is the only one, until it's dropped.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as in `deref`.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.lock.taken.store(false, Ordering::Release);
    }
}
