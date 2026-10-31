//! Event sets: 32 bits that threads wait on, and that anything can post to.

use crate::lock::{KCell, KernelGuard};
use crate::sync::WaitError;
use crate::time::Timeout;
pub use hermes_kcore::sync::event::Mode;
use hermes_kcore::sync::event::{Events, Wanted};

/// A set of 32 flags. Threads wait for any or all of those they care about, and all the changing
/// calls are safe from interrupt handlers, unlike a futex or a semaphore a post wakes all whose
/// wait it satisfies.
pub struct Event {
    state: KCell<Events>,
    #[cfg(CONFIG_MULTITHREADING)]
    waiters: KCell<crate::thread::WaitList>,
}

impl Event {
    pub const fn new() -> Self {
        Self {
            state: KCell::new(Events::new()),
            #[cfg(CONFIG_MULTITHREADING)]
            waiters: KCell::new(crate::thread::WaitList::new()),
        }
    }

    /// Sets these bits, leaving the others, and wakes whoever that satisfies.
    pub fn post(&'static self, bits: u32) {
        let mut guard = KernelGuard::lock();
        self.state.get(&mut guard.token).post(bits);
        self.deliver(&mut guard);
    }

    /// Makes the set exactly `bits`, and wakes whoever that satisfies.
    pub fn set(&'static self, bits: u32) {
        let mut guard = KernelGuard::lock();
        self.state.get(&mut guard.token).set(bits);
        self.deliver(&mut guard);
    }

    /// Makes the bits under `mask` as in `bits`, and wakes whoever that satisfies.
    pub fn set_masked(&'static self, bits: u32, mask: u32) {
        let mut guard = KernelGuard::lock();
        self.state.get(&mut guard.token).set_masked(bits, mask);
        self.deliver(&mut guard);
    }

    pub fn clear(&'static self, bits: u32) {
        let mut guard = KernelGuard::lock();
        self.state.get(&mut guard.token).clear(bits);
    }

    /// The current bits.
    pub fn bits(&'static self) -> u32 {
        let mut guard = KernelGuard::lock();
        self.state.get(&mut guard.token).bits()
    }

    /// Waits for any of the bits in `mask`, and returns those of them that are set.
    pub fn wait_any(&'static self, mask: u32, timeout: Timeout) -> Result<u32, WaitError> {
        self.wait(mask, Mode::Any, false, timeout)
    }

    /// Waits for all of the bits in `mask`, and returns them.
    pub fn wait_all(&'static self, mask: u32, timeout: Timeout) -> Result<u32, WaitError> {
        self.wait(mask, Mode::All, false, timeout)
    }

    /// As [`Event::wait_any`], clearing what it matched, so that a post isn't seen twice, or lost
    /// by clearing separately just after another arrived.
    pub fn take_any(&'static self, mask: u32, timeout: Timeout) -> Result<u32, WaitError> {
        self.wait(mask, Mode::Any, true, timeout)
    }

    /// As [`Event::wait_all`], clearing what it matched.
    pub fn take_all(&'static self, mask: u32, timeout: Timeout) -> Result<u32, WaitError> {
        self.wait(mask, Mode::All, true, timeout)
    }

    /// Waits as the arguments say. An empty mask can't be satisfied, so it waits out the timeout.
    pub fn wait(&'static self, mask: u32, mode: Mode, consume: bool, timeout: Timeout) -> Result<u32, WaitError> {
        self.wait_for(Wanted { mask, mode, consume }, timeout)
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn wait_for(&'static self, wanted: Wanted, timeout: Timeout) -> Result<u32, WaitError> {
        use crate::thread::{self, WaitData};
        let mut guard = KernelGuard::lock();
        if let Some(seen) = self.state.get(&mut guard.token).take(&wanted) {
            return Ok(seen);
        }
        let data = WaitData {
            ptr: 0,
            a: wanted.mask,
            b: wanted.flags(),
        };
        thread::wait_with(guard, &self.waiters, timeout, data).map(|data| data.a)
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn wait_for(&'static self, wanted: Wanted, timeout: Timeout) -> Result<u32, WaitError> {
        crate::sync::poll(timeout, |guard| self.state.get(&mut guard.token).take(&wanted))
    }

    /// Offers the set to each waiter in turn, most urgent first. This is the one place a wait can
    /// be satisfied without the waiter looking, and it runs with interrupts masked, but at most
    /// once per thread.
    #[cfg(CONFIG_MULTITHREADING)]
    fn deliver(&'static self, guard: &mut KernelGuard) {
        use crate::thread::{self, WaitData, WaitList};
        let list = self.waiters.get(&mut guard.token) as *mut WaitList;
        let mut woken = false;
        // SAFETY: from a live KCell, and the lock is held for all of this.
        let mut cursor = thread::kernel(guard).first_waiter(unsafe { &*list });
        while let Some(id) = cursor {
            let k = thread::kernel(guard);
            cursor = k.next_waiter(id);
            let data = k.wait_data(id);
            let wanted = Wanted::from_flags(data.a, data.b).expect("this file wrote these flags");
            if let Some(seen) = self.state.get(&mut guard.token).take(&wanted) {
                let k = thread::kernel(guard);
                k.set_wait_data(id, WaitData { a: seen, ..data });
                // SAFETY: as above.
                k.wake_waiter(unsafe { &mut *list }, id);
                woken = true;
            }
        }
        if woken {
            thread::reschedule_unless_isr();
        }
        // What's left after those waiting directly have consumed theirs.
        #[cfg(CONFIG_POLL)]
        {
            let bits = self.state.get(&mut guard.token).bits();
            crate::poll::notify(guard, core::ptr::from_ref(self) as usize, bits);
        }
    }

    /// Without threads, the one that may be waiting looks for itself after each interrupt.
    #[cfg(not(CONFIG_MULTITHREADING))]
    fn deliver(&'static self, _guard: &mut KernelGuard) {}

    #[cfg(CONFIG_POLL)]
    pub(crate) fn bits_locked(&'static self, token: &mut crate::lock::Token) -> u32 {
        self.state.get(token).bits()
    }

    /// For a system call, which has already decided the flags make sense.
    #[cfg(CONFIG_USERSPACE)]
    pub(crate) fn wait_from_user(&'static self, wanted: Wanted, timeout: Timeout) -> Result<u32, WaitError> {
        self.wait_for(wanted, timeout)
    }
}

impl Default for Event {
    fn default() -> Self {
        Self::new()
    }
}
