//! Atomic read-modify-write for a CPU that doesn't have it. Armv6-M and RV32E can load and store
//! atomically, and that's all, so `core`'s types have no `fetch_add` there, nor anything like it. Where that's the
//! case, the traits here provide them, by masking interrupts: on one core, that's all that atomicity
//! needs. It's not all an NMI needs, so an NMI handler can't use these, or share what they work on.
//!
//! Elsewhere there's nothing here. Code that uses these has the methods by importing them under
//! the same condition as this module's contents:
//!
//! ```ignore
//! #[cfg(not(target_has_atomic = "ptr"))]
//! use hermes_arch_api::atomic::*;
//! ```

#[cfg(not(target_has_atomic = "ptr"))]
pub use masked::*;

#[cfg(not(target_has_atomic = "ptr"))]
mod masked {
    use core::arch::asm;
    use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU16, AtomicU32, AtomicUsize, Ordering};

    /// Runs `body` with interrupts masked, in a way that's a barrier to the compiler, as an atomic
    /// operation has to be. RV32E never reorders on one hart as far as its own interrupts can tell.
    #[cfg(target_arch = "riscv32")]
    #[inline]
    fn masked<R>(body: impl FnOnce() -> R) -> R {
        let mstatus: usize;
        // SAFETY: reads and clears MIE, in machine mode, which is the only mode this runs in.
        unsafe { asm!("csrrci {}, mstatus, 8", out(reg) mstatus, options(nostack)) };
        let result = body();
        if mstatus & 8 != 0 {
            // SAFETY: interrupts were on, and this puts that back.
            unsafe { asm!("csrsi mstatus, 8", options(nostack)) };
        }
        result
    }

    /// Runs `body` with interrupts masked, in a way that's a barrier to the compiler, as an atomic
    /// operation has to be. Nothing ever reorders on this CPU, which has one core.
    #[cfg(target_arch = "arm")]
    #[inline]
    fn masked<R>(body: impl FnOnce() -> R) -> R {
        let primask: u32;
        // SAFETY: reads PRIMASK and masks interrupts.
        unsafe { asm!("mrs {}, primask", "cpsid i", out(reg) primask, options(nostack)) };
        let result = body();
        if primask & 1 == 0 {
            // SAFETY: interrupts were on, and this puts that back.
            unsafe { asm!("cpsie i", options(nostack)) };
        }
        result
    }

    /// Whatever value it holds.
    pub trait AtomicSwap {
        type Value: Copy + PartialEq;

        fn load_for_update(&self) -> Self::Value;
        fn store_for_update(&self, value: Self::Value);

        fn swap(&self, value: Self::Value, _order: Ordering) -> Self::Value {
            masked(|| {
                let old = self.load_for_update();
                self.store_for_update(value);
                old
            })
        }

        fn compare_exchange(
            &self,
            current: Self::Value,
            new: Self::Value,
            _success: Ordering,
            _failure: Ordering,
        ) -> Result<Self::Value, Self::Value> {
            masked(|| {
                let old = self.load_for_update();
                if old == current {
                    self.store_for_update(new);
                    Ok(old)
                } else {
                    Err(old)
                }
            })
        }

        fn compare_exchange_weak(
            &self,
            current: Self::Value,
            new: Self::Value,
            success: Ordering,
            failure: Ordering,
        ) -> Result<Self::Value, Self::Value> {
            self.compare_exchange(current, new, success, failure)
        }
    }

    /// Whatever can have arithmetic done on it, and bits set and cleared.
    pub trait AtomicArithmetic: AtomicSwap {
        fn apply(&self, change: impl FnOnce(Self::Value) -> Self::Value) -> Self::Value {
            masked(|| {
                let old = self.load_for_update();
                self.store_for_update(change(old));
                old
            })
        }

        fn fetch_add(&self, value: Self::Value, order: Ordering) -> Self::Value;
        fn fetch_sub(&self, value: Self::Value, order: Ordering) -> Self::Value;
        fn fetch_and(&self, value: Self::Value, order: Ordering) -> Self::Value;
        fn fetch_or(&self, value: Self::Value, order: Ordering) -> Self::Value;
    }

    impl AtomicSwap for AtomicBool {
        type Value = bool;

        fn load_for_update(&self) -> bool {
            self.load(Ordering::Relaxed)
        }

        fn store_for_update(&self, value: bool) {
            self.store(value, Ordering::Relaxed);
        }
    }

    macro_rules! integers {
        ($($atomic:ident: $value:ident),*) => {$(
            impl AtomicSwap for $atomic {
                type Value = $value;

                fn load_for_update(&self) -> $value {
                    self.load(Ordering::Relaxed)
                }

                fn store_for_update(&self, value: $value) {
                    self.store(value, Ordering::Relaxed);
                }
            }

            impl AtomicArithmetic for $atomic {
                fn fetch_add(&self, value: $value, _order: Ordering) -> $value {
                    self.apply(|old| old.wrapping_add(value))
                }

                fn fetch_sub(&self, value: $value, _order: Ordering) -> $value {
                    self.apply(|old| old.wrapping_sub(value))
                }

                fn fetch_and(&self, value: $value, _order: Ordering) -> $value {
                    self.apply(|old| old & value)
                }

                fn fetch_or(&self, value: $value, _order: Ordering) -> $value {
                    self.apply(|old| old | value)
                }
            }
        )*};
    }

    integers!(AtomicU8: u8, AtomicU16: u16, AtomicU32: u32, AtomicUsize: usize, AtomicI32: i32);
}
