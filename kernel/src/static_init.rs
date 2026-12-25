//! `CONFIG_STATIC_INIT_GNU`, as Zephyr's `kernel/init_static.c`: the functions a compiler leaves in
//! `.init_array` are called before the application's `main`. Those are C++'s constructors of objects
//! with static storage, a function for each source file that has any, and C's
//! `__attribute__((constructor))`.
//!
//! The linker script puts them in the order they're to run in: by priority, lowest number first, for
//! those that have one (`.init_array.NNNNN`), then the rest in link order. Within a source file,
//! C++'s rule is the order the objects are defined in, which is the compiler's doing.
//!
//! They run on the main thread, with the kernel up, its heap there and the `POST_KERNEL` devices
//! initialized, and before `APPLICATION`'s, where Zephyr has them. So a constructor may allocate, take a
//! mutex or sleep.

unsafe extern "C" {
    // Only the addresses matter, so the type is an opaque placeholder.
    static __init_array_start: u8;
    static __init_array_end: u8;
}

/// Calls each in turn, first to last.
pub(crate) fn run() {
    type Constructor = Option<unsafe extern "C" fn()>;
    let mut next = (&raw const __init_array_start).cast::<Constructor>();
    let end = (&raw const __init_array_end).cast::<Constructor>();
    while next < end {
        // SAFETY: between the two symbols the linker script has only `.init_array`'s words, each the
        // address of a function taking nothing, or zero.
        let constructor = unsafe { next.read() };
        if let Some(constructor) = constructor {
            // SAFETY: what the compiler put there to be called once, before `main`, which is now.
            unsafe { constructor() };
        }
        next = next.wrapping_add(1);
    }
}
