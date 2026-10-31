//! A module's data is its own, and has the fast mutex and futexes like any domain's.
#![no_std]
#![no_main]

use core::sync::atomic::AtomicU32;
use hermes_user::{Error, Mutex, futex_wait, futex_wake};

static WORD: AtomicU32 = AtomicU32::new(5);
static COUNTER: Mutex<u32> = Mutex::new(0);
static OTHER: AtomicU32 = AtomicU32::new(0);

fn check(condition: bool, code: usize) {
    if !condition {
        hermes_user::exit(code);
    }
}

fn main() {
    check(futex_wait(&WORD, 4, 0) == Err(Error::Again), 1);
    check(futex_wait(&WORD, 5, 0) == Err(Error::TimedOut), 2);
    check(futex_wait(&WORD, 5, 2) == Err(Error::TimedOut), 3);
    check(futex_wake(&WORD, 1) == Ok(0), 4);
    check(futex_wake(&OTHER, 1) == Ok(0), 5);
    for _ in 0..100 {
        *COUNTER.lock() += 1;
    }
    check(*COUNTER.lock() == 100, 6);
    check(COUNTER.try_lock().is_some(), 7);
    // Its own code, which it can read but not write.
    // SAFETY: the kernel checks this.
    let code =
        unsafe { hermes_arch_api::syscall(hermes_user::sys::FUTEX_WAKE, main as *const () as usize & !3, 1, 0, 0) };
    check(Error::from_wire(code) == Err(Error::BadAddress), 8);
}

hermes_user::app!(name = "uses_futex", stack = 8192, priority = 12, main);
