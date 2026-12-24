//! The part of the C++ runtime that's the kernel's business, with `CONFIG_CPP`: the guards of
//! function-local statics, on a kernel mutex, and the atomic operations a compiler calls out for on a
//! CPU that has no instructions for them. The rest, which is C++'s own, is `lib/cpp`. See
//! `docs/DESIGN.md` §7.80.
//!
//! **Guards.** The Itanium C++ ABI, which every target here follows (Arm's own differs only in the
//! guard's size): a guard is a word or two beside the static, whose first byte is non-zero once the
//! object is constructed, which the compiler's code reads by itself before calling anything. Otherwise
//! it calls `__cxa_guard_acquire`, which says whether this thread is to construct it, and then
//! `__cxa_guard_release`, or `__cxa_guard_abort` if the constructor threw, which nothing here can.
//!
//! One recursive mutex is held from acquire to release, as libsupc++ does it: a second thread arriving
//! at the same static waits until the first has finished, and then finds it done; a constructor that
//! reaches another static of its own goes straight through; and one that comes back to the static it's
//! constructing, which the standard leaves undefined, is stopped with a panic rather than left to
//! deadlock or construct twice. What it costs is that two threads constructing two unrelated statics
//! take turns, and that a constructor waiting for a thread that's waiting for any guard waits for
//! ever. The second byte is this module's: the object is being constructed.
//!
//! So a function's static is a thread's to construct. One that's been constructed is only a load of its
//! guard, from anywhere. Reached for the first time in an interrupt handler, it panics, as a mutex is a
//! thread's (`CONFIG_ASSERT`), unless what was interrupted is itself in the middle of constructing a
//! static, which the handler then passes for. Before there are threads there's nobody to own the mutex,
//! and that panics too, but only a driver's initialization calling C++ would do it: the constructors in
//! `.init_array` run on the main thread. What an interrupt handler needs, a thread calls for once first.

use core::ffi::c_int;
use core::sync::atomic::{AtomicU8, Ordering};
use hermes::lock::KernelGuard;
use hermes::sync::Mutex;
use hermes::time::Timeout;

static GUARDS: Mutex = Mutex::new();

/// # Safety
/// `guard` is a C++ guard variable: at least four bytes, zero until its object is constructed.
unsafe fn bytes<'a>(guard: *mut u8) -> (&'a AtomicU8, &'a AtomicU8) {
    // SAFETY: as the caller says, and an atomic byte is a byte, with any alignment.
    unsafe { (&*guard.cast::<AtomicU8>(), &*guard.add(1).cast::<AtomicU8>()) }
}

/// 1 if the caller is to construct the object and then call `__cxa_guard_release`, with every other
/// thread kept out meanwhile; 0 if it's been constructed.
///
/// # Safety
/// As [`bytes`], called by the compiler's code for a function-local static, from a thread.
#[unsafe(no_mangle)]
unsafe extern "C" fn __cxa_guard_acquire(guard: *mut u8) -> c_int {
    // SAFETY: as the caller says.
    let (done, pending) = unsafe { bytes(guard) };
    if done.load(Ordering::Acquire) != 0 {
        return 0;
    }
    GUARDS.lock(Timeout::Forever).expect("waiting forever can't fail");
    if done.load(Ordering::Acquire) != 0 {
        // Someone else constructed it while this waited.
        GUARDS.unlock().expect("this thread holds it");
        return 0;
    }
    // The mutex is recursive, so only this thread could have left it pending and be here again. A
    // load and a store, as the mutex is what keeps others out, and not every CPU here can swap.
    assert!(
        pending.load(Ordering::Relaxed) == 0,
        "a C++ static's constructor reached the static it's constructing"
    );
    pending.store(1, Ordering::Relaxed);
    1
}

/// The object is constructed: says so, and lets the others in.
///
/// # Safety
/// As [`bytes`], after `__cxa_guard_acquire` returned 1 for the same guard on this thread.
#[unsafe(no_mangle)]
unsafe extern "C" fn __cxa_guard_release(guard: *mut u8) {
    // SAFETY: as the caller says.
    let (done, pending) = unsafe { bytes(guard) };
    pending.store(0, Ordering::Relaxed);
    done.store(1, Ordering::Release);
    GUARDS.unlock().expect("this thread holds it");
}

/// The constructor didn't finish: the next thread to arrive tries again.
///
/// # Safety
/// As `__cxa_guard_release`.
#[unsafe(no_mangle)]
unsafe extern "C" fn __cxa_guard_abort(guard: *mut u8) {
    // SAFETY: as the caller says.
    let (_, pending) = unsafe { bytes(guard) };
    pending.store(0, Ordering::Relaxed);
    GUARDS.unlock().expect("this thread holds it");
}

/// `__atomic_*`, as GCC's libatomic names them and LLVM calls them where the CPU can't do it in an
/// instruction or a short loop: an Armv6-M or an RV32E of any size, a 32-bit CPU of 64 bits. Under the
/// kernel's lock, which masks interrupts and keeps other CPUs out, so each is one step to everything
/// else, and to an interrupt handler's use of the same object. The memory orders asked for are ignored:
/// this is the strongest. Zephyr's `lib/cpp/abi/cpp_atomics.c` has the sizes up to four, with
/// interrupts masked.
macro_rules! atomics {
    ($type:ty: $load:ident, $store:ident, $exchange:ident, $compare_exchange:ident,
     $add:ident, $sub:ident, $and:ident, $or:ident, $xor:ident, $nand:ident) => {
        /// # Safety
        /// `object` is a valid, aligned object of this size, as the compiler's call makes it.
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $load(object: *const $type, _order: c_int) -> $type {
            let _guard = KernelGuard::lock();
            // SAFETY: as the caller says, with nothing else at it under the lock.
            unsafe { object.read_volatile() }
        }

        /// # Safety
        /// As above.
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $store(object: *mut $type, value: $type, _order: c_int) {
            let _guard = KernelGuard::lock();
            // SAFETY: as above.
            unsafe { object.write_volatile(value) }
        }

        /// # Safety
        /// As above.
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $exchange(object: *mut $type, value: $type, _order: c_int) -> $type {
            let _guard = KernelGuard::lock();
            // SAFETY: as above.
            unsafe {
                let old = object.read_volatile();
                object.write_volatile(value);
                old
            }
        }

        /// True if `object` held `*expected` and now holds `desired`; otherwise `*expected` is what
        /// it holds.
        ///
        /// # Safety
        /// As above, and `expected` is the caller's own.
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $compare_exchange(
            object: *mut $type,
            expected: *mut $type,
            desired: $type,
            _weak: bool,
            _success: c_int,
            _failure: c_int,
        ) -> bool {
            let _guard = KernelGuard::lock();
            // SAFETY: as above.
            unsafe {
                let old = object.read_volatile();
                if old == expected.read_unaligned() {
                    object.write_volatile(desired);
                    true
                } else {
                    expected.write_unaligned(old);
                    false
                }
            }
        }

        atomics!(@fetch $type, $add, |old: $type, value: $type| old.wrapping_add(value));
        atomics!(@fetch $type, $sub, |old: $type, value: $type| old.wrapping_sub(value));
        atomics!(@fetch $type, $and, |old: $type, value: $type| old & value);
        atomics!(@fetch $type, $or, |old: $type, value: $type| old | value);
        atomics!(@fetch $type, $xor, |old: $type, value: $type| old ^ value);
        atomics!(@fetch $type, $nand, |old: $type, value: $type| !(old & value));
    };
    (@fetch $type:ty, $name:ident, $new:expr) => {
        /// What `object` held before.
        ///
        /// # Safety
        /// `object` is a valid, aligned object of this size, as the compiler's call makes it.
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(object: *mut $type, value: $type, _order: c_int) -> $type {
            let _guard = KernelGuard::lock();
            // SAFETY: as the caller says, with nothing else at it under the lock.
            unsafe {
                let old = object.read_volatile();
                object.write_volatile($new(old, value));
                old
            }
        }
    };
}

/// The same for an object of any size, or one of a size above that isn't aligned to it, as a 64-bit
/// integer needn't be on 32-bit x86: the compiler passes the size and where the values are.
///
/// # Safety
/// `object` and `out` are `size` bytes each, as the compiler's call makes them.
#[unsafe(no_mangle)]
unsafe extern "C" fn __atomic_load(size: usize, object: *const u8, out: *mut u8, _order: c_int) {
    let _guard = KernelGuard::lock();
    // SAFETY: as the caller says, with nothing else at it under the lock.
    unsafe { core::ptr::copy_nonoverlapping(object, out, size) }
}

/// # Safety
/// `object` and `value` are `size` bytes each.
#[unsafe(no_mangle)]
unsafe extern "C" fn __atomic_store(size: usize, object: *mut u8, value: *const u8, _order: c_int) {
    let _guard = KernelGuard::lock();
    // SAFETY: as above.
    unsafe { core::ptr::copy_nonoverlapping(value, object, size) }
}

/// # Safety
/// `object`, `value` and `out` are `size` bytes each, and `out` is neither of the others.
#[unsafe(no_mangle)]
unsafe extern "C" fn __atomic_exchange(size: usize, object: *mut u8, value: *const u8, out: *mut u8, _order: c_int) {
    let _guard = KernelGuard::lock();
    // SAFETY: as above.
    unsafe {
        core::ptr::copy_nonoverlapping(object, out, size);
        core::ptr::copy_nonoverlapping(value, object, size);
    }
}

/// True if `object` held what `expected` does and now holds what `desired` does; otherwise `expected`
/// is given what it holds.
///
/// # Safety
/// `object`, `expected` and `desired` are `size` bytes each.
#[unsafe(no_mangle)]
unsafe extern "C" fn __atomic_compare_exchange(
    size: usize,
    object: *mut u8,
    expected: *mut u8,
    desired: *const u8,
    _success: c_int,
    _failure: c_int,
) -> bool {
    let _guard = KernelGuard::lock();
    // SAFETY: as above.
    unsafe {
        let same = (0..size).all(|at| object.add(at).read_volatile() == expected.add(at).read());
        if same {
            core::ptr::copy_nonoverlapping(desired, object, size);
        } else {
            core::ptr::copy_nonoverlapping(object, expected, size);
        }
        same
    }
}

atomics!(u8: __atomic_load_1, __atomic_store_1, __atomic_exchange_1, __atomic_compare_exchange_1,
    __atomic_fetch_add_1, __atomic_fetch_sub_1, __atomic_fetch_and_1, __atomic_fetch_or_1,
    __atomic_fetch_xor_1, __atomic_fetch_nand_1);
atomics!(u16: __atomic_load_2, __atomic_store_2, __atomic_exchange_2, __atomic_compare_exchange_2,
    __atomic_fetch_add_2, __atomic_fetch_sub_2, __atomic_fetch_and_2, __atomic_fetch_or_2,
    __atomic_fetch_xor_2, __atomic_fetch_nand_2);
atomics!(u32: __atomic_load_4, __atomic_store_4, __atomic_exchange_4, __atomic_compare_exchange_4,
    __atomic_fetch_add_4, __atomic_fetch_sub_4, __atomic_fetch_and_4, __atomic_fetch_or_4,
    __atomic_fetch_xor_4, __atomic_fetch_nand_4);
atomics!(u64: __atomic_load_8, __atomic_store_8, __atomic_exchange_8, __atomic_compare_exchange_8,
    __atomic_fetch_add_8, __atomic_fetch_sub_8, __atomic_fetch_and_8, __atomic_fetch_or_8,
    __atomic_fetch_xor_8, __atomic_fetch_nand_8);
