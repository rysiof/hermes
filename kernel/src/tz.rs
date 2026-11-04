//! Calls into the TrustZone-M Secure image, from a kernel in Non-secure state.
//!
//! The Secure image has one stack for these calls, so only one thread may be inside it at a time:
//! a second, coming in while the first is preempted there, would push its frames where the first's
//! interrupted state is, and the first would come back to the second's. So with
//! `CONFIG_ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS` calls take a mutex, and the thread inside can be
//! switched out, to be switched back by the EXC_RETURN it kept, which says Secure state. Without
//! it, a call holds the scheduler lock: interrupts are still taken, and come back to the Secure
//! image, but no other thread runs until it's done. Interrupt handlers can't call at all, as they'd
//! be on that same stack. Neither can user mode, which has no system call for it.
//! See `docs/DESIGN.md` §7.40.

use hermes_tz::abi::{self, MAGIC, REFUSED, TIMED_OUT};
pub use hermes_tz::abi::{Call, Fault, FaultKind};

/// The Secure image's table of veneers, from the devicetree.
const TABLE: usize = hermes_dt::labels::secure_calls::REG_ADDR;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// From an interrupt handler, which can't call.
    InInterrupt,
    /// The Secure image refused the arguments, such as a pointer to memory the caller can't read.
    Refused,
    TimedOut,
    /// The Secure image isn't the one this kernel was built for.
    WrongVersion(u64),
}

#[cfg(all(CONFIG_MULTITHREADING, CONFIG_ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS))]
static INSIDE: crate::sync::Mutex = crate::sync::Mutex::new();

/// This thread's turn in the Secure image, for as long as it's held.
struct Turn;

impl Turn {
    fn take() -> Self {
        #[cfg(all(CONFIG_MULTITHREADING, CONFIG_ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS))]
        INSIDE
            .lock(crate::time::Timeout::Forever)
            .expect("a thread can always wait for the Secure image");
        #[cfg(all(CONFIG_MULTITHREADING, not(CONFIG_ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS)))]
        crate::thread::sched_lock();
        Self
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        #[cfg(all(CONFIG_MULTITHREADING, CONFIG_ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS))]
        INSIDE.unlock().expect("this thread holds it");
        #[cfg(all(CONFIG_MULTITHREADING, not(CONFIG_ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS)))]
        crate::thread::sched_unlock();
    }
}

/// Makes `call`, one thread at a time, and answers its two words as one.
pub fn call(call: Call, a0: u32, a1: u32, a2: u32) -> Result<u64, Error> {
    if crate::irq::in_isr() {
        return Err(Error::InInterrupt);
    }
    let turn = Turn::take();
    // SAFETY: the table the devicetree says the Secure image has, and one thread inside at a time,
    // by the turn taken, or with no threads, by there being one.
    let answer = unsafe { hermes_tz::nonsecure::call(TABLE, call, a0, a1, a2) };
    drop(turn);
    match answer {
        REFUSED => Err(Error::Refused),
        TIMED_OUT => Err(Error::TimedOut),
        answer => Ok(answer),
    }
}

/// Checks that the Secure image speaks this kernel's version of the ABI.
pub fn check_version() -> Result<(), Error> {
    match call(Call::Version, 0, 0, 0)? {
        MAGIC => Ok(()),
        other => Err(Error::WrongVersion(other)),
    }
}

/// Adds `add` to the Secure image's counter, which spins `spin` times in the middle, and answers
/// the sum.
pub fn counter_add(add: u32, spin: u32) -> Result<u32, Error> {
    call(Call::CounterAdd, add, spin, 0).map(|sum| sum as u32)
}

/// How many times the Secure image found a second call to `counter_add` inside with another.
pub fn overlaps() -> Result<u32, Error> {
    call(Call::Overlaps, 0, 0, 0).map(|count| count as u32)
}

/// Has the Secure image look at the word at `address` until it isn't zero, at most `limit` times,
/// and answers how many it took. Refused if this side couldn't read that word itself.
pub fn wait_flag(address: usize, limit: u32) -> Result<u32, Error> {
    call(Call::WaitFlag, address as u32, limit, 0).map(|looked| looked as u32)
}

/// Says the next fault this side causes, of the kinds the Secure image reports, is on purpose: it's
/// recorded for `last_fault`, and the instruction that caused it is stepped over. Any other fault
/// that reaches the Secure image stops the machine.
pub fn expect_fault() {
    let _ = call(Call::ExpectFault, 0, 0, 0);
}

/// The fault recorded since `expect_fault`, if any.
pub fn last_fault() -> Result<Option<Fault>, Error> {
    call(Call::LastFault, 0, 0, 0).map(Fault::from_word)
}

const _: () = assert!(abi::CALLS == 6);
