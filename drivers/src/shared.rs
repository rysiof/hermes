//! What the clock and watchdog drivers share: state touched from both threads and interrupts, and
//! the callbacks those interrupts make.

use core::cell::UnsafeCell;
use hermes_arch::Cpu;
use hermes_arch_api::Arch;

/// State shared with a driver's interrupt handler. Drivers can't use the kernel's lock, as they sit
/// below it, but masking interrupts is all that lock does here too.
pub struct IrqCell<T> {
    value: UnsafeCell<T>,
    /// With several CPUs, masking interrupts only keeps out this one.
    #[cfg(CONFIG_SMP)]
    lock: hermes_kcore::spin::TestAndSet,
}

// SAFETY: `with` is the only way in, and keeps interrupts masked throughout, and other CPUs out.
unsafe impl<T: Send> Sync for IrqCell<T> {}

impl<T> IrqCell<T> {
    pub const fn new(value: T) -> Self {
        Self {
            value: UnsafeCell::new(value),
            #[cfg(CONFIG_SMP)]
            lock: hermes_kcore::spin::TestAndSet::new(),
        }
    }

    /// Runs `body` with interrupts masked. It must not call back into `with` on the same cell.
    pub fn with<R>(&self, body: impl FnOnce(&mut T) -> R) -> R {
        let key = Cpu::irq_lock();
        #[cfg(CONFIG_SMP)]
        self.lock.lock();
        // SAFETY: interrupts are masked, so nothing else on this CPU can be in here, no other CPU
        // can get past the lock, and `body` doesn't come back in, by this method's contract.
        let result = body(unsafe { &mut *self.value.get() });
        #[cfg(CONFIG_SMP)]
        self.lock.unlock();
        Cpu::irq_unlock(key);
        result
    }
}

/// A function for an interrupt handler to call, with something to tell its callers apart.
#[derive(Clone, Copy)]
pub struct Callback {
    pub function: fn(usize),
    pub arg: usize,
}

impl Callback {
    pub const fn new(function: fn(usize), arg: usize) -> Self {
        Self { function, arg }
    }

    pub fn call(self) {
        (self.function)(self.arg);
    }
}

/// Port I/O, on the one board that has any.
#[cfg(any(CONFIG_ARCH_X86_64, CONFIG_ARCH_X86))]
pub mod port {
    use core::arch::asm;

    pub fn read8(port: u16) -> u8 {
        let value: u8;
        // SAFETY: drivers only use ports the devicetree or a chipset's manual gives them.
        unsafe { asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack)) };
        value
    }

    pub fn write8(port: u16, value: u8) {
        // SAFETY: as in `read8`.
        unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack)) };
    }

    pub fn read16(port: u16) -> u16 {
        let value: u16;
        // SAFETY: as in `read8`.
        unsafe { asm!("in ax, dx", in("dx") port, out("ax") value, options(nomem, nostack)) };
        value
    }

    pub fn write16(port: u16, value: u16) {
        // SAFETY: as in `read8`.
        unsafe { asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack)) };
    }

    pub fn write32(port: u16, value: u32) {
        // SAFETY: as in `read8`.
        unsafe { asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack)) };
    }

    pub fn read32(port: u16) -> u32 {
        let value: u32;
        // SAFETY: as in `read8`.
        unsafe { asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack)) };
        value
    }
}

/// A block of 32-bit registers.
#[derive(Clone, Copy)]
pub struct Mmio(pub usize);

impl Mmio {
    pub fn read(self, offset: usize) -> u32 {
        // SAFETY: drivers only build this from an address the devicetree or a bus gave them, and
        // offsets from the device's manual.
        unsafe { ((self.0 + offset) as *const u32).read_volatile() }
    }

    pub fn write(self, offset: usize, value: u32) {
        // SAFETY: as in `read`.
        unsafe { ((self.0 + offset) as *mut u32).write_volatile(value) }
    }
}
