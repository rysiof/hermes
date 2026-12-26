//! The direction flag is the interrupted code's own. A `memmove` that goes backwards has it set, and an interrupt can
//! come in the middle of one, so a handler, and a thread it switches to, have to start with it clear, as the ABI says.
//! With it set every `rep movs` of theirs writes below where it should.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{Arch, Cpu, irq};

const DIRECTION: usize = 1 << 10;
/// Every flag at once, which no CPU has.
const NOT_YET: usize = usize::MAX;

static IN_HANDLER: AtomicUsize = AtomicUsize::new(NOT_YET);
static IN_THREAD: AtomicUsize = AtomicUsize::new(NOT_YET);
static WAKE: Semaphore = Semaphore::new(0, 1);

#[cfg(target_arch = "x86_64")]
macro_rules! push_flags {
    () => {
        "pushfq"
    };
}
#[cfg(target_arch = "x86")]
macro_rules! push_flags {
    () => {
        "pushfd"
    };
}

#[inline(always)]
fn flags() -> usize {
    let flags;
    // SAFETY: only looks at the flags, by way of the stack.
    unsafe { asm!(push_flags!(), "pop {}", out(reg) flags, options(preserves_flags)) };
    flags
}

fn on_soft() {
    IN_HANDLER.store(flags(), SeqCst);
    WAKE.give();
}

fn woken() {
    WAKE.take(Timeout::Forever).unwrap();
    IN_THREAD.store(flags(), SeqCst);
}

// More urgent than the thread that's interrupted, so it's switched to as the interrupt ends.
hermes::thread!(WOKEN, stack = 4096, priority = 2, woken);

/// Has an interrupt come in with the flag set. Says what the handler had seen while it was, and what the flags were
/// after it.
fn interrupted_going_backwards() -> (usize, usize) {
    let key = Cpu::irq_lock();
    irq::raise_soft();
    let (seen, flags);
    // SAFETY: lets the interrupt in, as `irq_unlock` does after, only reads the static, and leaves the direction flag clear
    // again.
    unsafe {
        asm!(
            "std", "sti", "nop", "nop",
            "mov {seen}, [{at}]", push_flags!(), "pop {flags}",
            "cld",
            at = in(reg) IN_HANDLER.as_ptr(), seen = out(reg) seen, flags = out(reg) flags,
        )
    };
    Cpu::irq_unlock(key);
    (seen, flags)
}

hermes::ktest! {
    fn a_handler_and_the_thread_it_switches_to_go_forwards() {
        irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
        WOKEN.start();
        let (in_handler, after) = interrupted_going_backwards();
        irq::disconnect(irq::SOFT_LINE);
        WOKEN.join();
        assert_ne!(in_handler, NOT_YET, "it came in too late");
        assert_eq!(in_handler & DIRECTION, 0, "the handler's");
        assert_eq!(IN_THREAD.load(SeqCst) & DIRECTION, 0, "the thread's");
        assert_ne!(after & DIRECTION, 0, "what was interrupted has lost its own");
    }
}

hermes::ktest_main!("direction_interrupt");
