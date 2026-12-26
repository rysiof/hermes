//! A value per thread, by `THREAD_LOCAL_VALUES`. Zephyr's `THREAD_LOCAL_STORAGE` is something else, the
//! compiler's: a `__thread` variable is an offset from a register the context switch sets. `#[thread_local]`
//! isn't in stable Rust, so this is the shape that is: one value per slot of the thread table, created the
//! first time a thread looks, which costs each access the kernel lock to find out who's asking, and no
//! switch anything.
//!
//! ```ignore
//! static LAST_ERROR: ThreadLocal<Cell<i32>> = ThreadLocal::new(|| Cell::new(0));
//! LAST_ERROR.with(|error| error.set(-5));
//! ```
//!
//! A slot gets used again, and the thread after it starts with a new value, which is what the
//! generation's for. The value of a thread that's finished stays until then, so a type with a `Drop`
//! doesn't get dropped when its thread ends, and when it does, it's on whoever started looking next.

use super::*;

struct Entry<T> {
    generation: u32,
    value: T,
}

pub struct ThreadLocal<T> {
    init: fn() -> T,
    values: UnsafeCell<[MaybeUninit<Entry<T>>; THREADS]>,
    present: KCell<[bool; THREADS]>,
}

// SAFETY: a thread only reaches the entry for its own slot, one thread at a time has a slot, and all it
// gets is a reference that doesn't leave `with`. The value can be dropped on a different thread, hence `Send`.
unsafe impl<T: Send> Sync for ThreadLocal<T> {}

impl<T: Send + 'static> ThreadLocal<T> {
    pub const fn new(init: fn() -> T) -> Self {
        Self {
            init,
            values: UnsafeCell::new([const { MaybeUninit::uninit() }; THREADS]),
            present: KCell::new([false; THREADS]),
        }
    }

    /// Calls `f` with this thread's value, making it if it's the first time. `init` runs with no lock
    /// held. For threads, not handlers: a handler has no thread of its own, and could interrupt its
    /// thread's use of this one. The reference can't leave `f`, so a value is only replaced with none
    /// around. Use `Cell` or the like to change it.
    pub fn with<R>(&'static self, f: impl FnOnce(&T) -> R) -> R {
        assert!(!crate::irq::in_isr(), "a thread-local value in an interrupt handler");
        let (index, generation, present) = {
            let mut guard = KernelGuard::lock();
            let k = kernel(&mut guard);
            let index = k.current().index();
            let generation = k.slots[index].generation;
            (
                index,
                generation,
                core::mem::replace(&mut self.present.get(&mut guard.token)[index], true),
            )
        };
        // SAFETY: in bounds, and this thread is the only one using this slot.
        let entry = unsafe { self.values.get().cast::<MaybeUninit<Entry<T>>>().add(index) };
        // SAFETY: `present` says whether this holds an `Entry`, and nothing else touches it.
        let stale = present && unsafe { (*entry).assume_init_ref().generation } != generation;
        if stale {
            // SAFETY: as above. It's a thread gone, whose `with`, if any, will never come back.
            unsafe { (*entry).assume_init_drop() };
        }
        if !present || stale {
            let value = (self.init)();
            // SAFETY: as above.
            unsafe { (*entry).write(Entry { generation, value }) };
        }
        // SAFETY: filled in, if not before then just now, and no `&mut` to it can exist from here on,
        // as replacing it takes a new thread on this slot.
        f(unsafe { &(*entry).assume_init_ref().value })
    }
}
