//! The Rust half of Hermes' C library: what C calls by name, over the kernel. See `docs/DESIGN.md` §7.46.
//!
//! Every export is `extern "C"`, `#[unsafe(no_mangle)]` and not `pub`: C is what calls them, by the names
//! and types `lib/c/include` declares, and nothing in Rust does. They take raw pointers from C and trust
//! them as far as C's own rules say a caller must make them good, and no further: a null where the
//! standard allows one is handled, and an object's state word is checked where POSIX says to detect a bad
//! one. A panic below any of them ends the image, as every panic here does: nothing unwinds into C.
//!
//! An image that's all C gets a crate root from `build/defs.bzl` that calls [`run_main`].
#![no_std]
// What only POSIX uses goes unused without it.
#![cfg_attr(
    not(all(
        CONFIG_POSIX_THREADS,
        CONFIG_POSIX_CLOCK,
        CONFIG_POSIX_TIMERS,
        CONFIG_POSIX_MESSAGE_PASSING,
        CONFIG_POSIX_FILE_SYSTEM,
        CONFIG_NET_SOCKETS_POSIX_NAMES
    )),
    allow(dead_code)
)]

extern crate alloc;

mod console;
#[cfg(CONFIG_CPP)]
mod cpp;
mod device;
mod errno;
mod fd;
mod heap;
mod msgq;
mod sync;
mod thread;
mod time;
mod timer;

#[cfg(CONFIG_BOOTARGS)]
mod bootargs;
mod posix;

#[cfg(not(all(CONFIG_MULTITHREADING, CONFIG_DYNAMIC_THREAD, CONFIG_HEAP)))]
compile_error!("C on Hermes needs CONFIG_MULTITHREADING, CONFIG_DYNAMIC_THREAD and CONFIG_HEAP: see lib/c/Kconfig");

use core::ffi::{CStr, c_char, c_int};

unsafe extern "C" {
    /// The application's, in C.
    fn main(argc: c_int, argv: *mut *mut c_char) -> c_int;
}

/// The most arguments `main` is given.
const MAX_ARGS: usize = 16;

/// Runs C's `main` on this thread with `args` as its `argv`, the first being the program's name, and ends
/// the image with what it returns, as `exit` would: 0 as success, anything else as failure.
pub fn run_main(args: &[&'static CStr]) -> ! {
    sync::check_abi();
    // With BOOTARGS, what the machine was booted with instead, if there's anything.
    #[cfg(CONFIG_BOOTARGS)]
    {
        let (argc, argv) = bootargs::argv();
        if argc > 0 {
            // SAFETY: as below: `argv` ends with a null, and what it points at lives for good.
            let status = unsafe { main(argc as c_int, argv) };
            // SAFETY: as below.
            unsafe { exit(status) }
        }
    }
    let mut argv = [core::ptr::null_mut::<c_char>(); MAX_ARGS + 1];
    let argc = args.len().min(MAX_ARGS);
    for (slot, arg) in argv.iter_mut().zip(args.iter().take(argc)) {
        *slot = arg.as_ptr().cast_mut();
    }
    // SAFETY: `main` is the application's, with C's signature for it; `argv` ends with a null, and what
    // it points at is static. C may write to the strings, which a C program has a right to, but these
    // are in read-only memory, which no program here has done.
    let status = unsafe { main(argc as c_int, argv.as_mut_ptr()) };
    // SAFETY: `exit` is the C library's, which runs atexit's functions and flushes streams first.
    unsafe { exit(status) }
}

unsafe extern "C" {
    fn exit(status: c_int) -> !;
}
