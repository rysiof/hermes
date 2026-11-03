//! Futexes: waiting on the value of a word of memory, with nothing in the kernel per word.
//!
//! Most of what a futex is for happens without the kernel, in the atomics of whoever uses the
//! word. The kernel's part is the one thing they can't do alone: to go to sleep only if the word
//! still holds what they last saw, with no gap for a wake to slip through.

use crate::lock::KernelGuard;
use crate::sync::WaitError;
use crate::time::Timeout;
use core::sync::atomic::{AtomicU32, Ordering};

/// Why a [`Futex::wait`] came back without being woken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FutexError {
    /// The word didn't hold the expected value, so there was nothing to wait for.
    ValueChanged,
    Wait(WaitError),
}

/// Wakes everyone waiting on a futex.
pub const WAKE_ALL: usize = usize::MAX;

/// A word that threads can wait on while it holds a value. It can be used from kernel code, and
/// when it's inside a domain's memory, by that domain's threads through `hermes_user`.
pub struct Futex {
    word: AtomicU32,
    #[cfg(not(CONFIG_MULTITHREADING))]
    woken: crate::lock::KCell<bool>,
}

impl Futex {
    pub const fn new(value: u32) -> Self {
        Self {
            word: AtomicU32::new(value),
            #[cfg(not(CONFIG_MULTITHREADING))]
            woken: crate::lock::KCell::new(false),
        }
    }

    /// The word itself, which is how anything but waiting and waking gets done.
    pub fn word(&self) -> &AtomicU32 {
        &self.word
    }
}

#[cfg(all(CONFIG_MULTITHREADING, CONFIG_USERSPACE))]
pub(crate) use threaded::thread_killed;
#[cfg(CONFIG_USERSPACE)]
pub(crate) use threaded::{wait_from_user, wake_from_user};
#[cfg(all(CONFIG_MULTITHREADING, CONFIG_SPI_PL022_INTERRUPT))]
pub(crate) use threaded::{wait_word, wake_word};

#[cfg(CONFIG_MULTITHREADING)]
mod threaded {
    use super::*;
    use crate::lock::KCell;
    use crate::thread::{self, WaitList, kernel, reschedule_unless_isr};
    #[cfg(CONFIG_USERSPACE)]
    use hermes_kcore::ThreadId;
    use hermes_kcore::sync::futex::FutexTable;

    const THREADS: usize = hermes_config::MAX_THREADS as usize;

    static TABLE: KCell<FutexTable<THREADS>> = KCell::new(FutexTable::new());
    /// One per thread, as a thread waits on one word at a time: see [`FutexTable`].
    static QUEUES: [KCell<WaitList>; THREADS] = [const { KCell::new(WaitList::new()) }; THREADS];

    /// Blocks on the word at `addr` if it holds `expected`. The caller has checked the address, and
    /// has held the lock since, so that nothing can come between that and the read here, and
    /// nothing can get between this read and the thread being on the queue.
    ///
    /// `pin` is whatever keeps the word from faulting for that read, let go right after it.
    fn wait_at<P>(
        mut guard: KernelGuard,
        addr: usize,
        expected: u32,
        timeout: Timeout,
        pin: P,
    ) -> Result<(), FutexError> {
        // SAFETY: the caller checked it's mapped and aligned. It's an atomic, because the threads
        // using this word are, and it may be anything at all, which doesn't matter for a u32.
        let value = unsafe { AtomicU32::from_ptr(addr as *mut u32) }.load(Ordering::SeqCst);
        drop(pin);
        if value != expected {
            return Err(FutexError::ValueChanged);
        }
        if timeout == Timeout::NoWait {
            return Err(FutexError::Wait(WaitError::WouldBlock));
        }
        let me = kernel(&mut guard).current();
        let queue = {
            let token = &mut guard.token;
            // SAFETY: from a live KCell, whose borrow ends here, with the lock held throughout.
            let table = unsafe { &mut *(TABLE.get(token) as *mut FutexTable<THREADS>) };
            table
                .claim(addr, |queue| QUEUES[queue].get(token).is_empty())
                .expect("a queue per thread, and this one isn't waiting")
        };
        let result = thread::wait(guard, &QUEUES[queue], timeout);
        let mut guard = KernelGuard::lock();
        TABLE.get(&mut guard.token).clear_woken(me.index());
        result.map_err(FutexError::Wait)
    }

    /// Wakes up to `count` threads waiting on the word at `addr`, most urgent first.
    fn wake_at(guard: &mut KernelGuard, addr: usize, count: usize) -> usize {
        let Some(queue) = TABLE.get(&mut guard.token).queue_of(addr) else {
            return 0;
        };
        let mut woken = 0;
        while woken < count {
            let list = QUEUES[queue].get(&mut guard.token) as *mut WaitList;
            // SAFETY: from a live KCell, with the lock held.
            let Some(id) = kernel(guard).wake_one(unsafe { &mut *list }) else {
                break;
            };
            TABLE.get(&mut guard.token).note_woken(id.index(), addr);
            woken += 1;
        }
        if woken > 0 {
            reschedule_unless_isr();
        }
        woken
    }

    /// A thread is being ended. Any wait is already over, by way of its wait list. What can't be
    /// left is a wake it was chosen for and hasn't got back from, as that was somebody's turn.
    #[cfg(CONFIG_USERSPACE)]
    pub(crate) fn thread_killed(guard: &mut KernelGuard, id: ThreadId) {
        if let Some(addr) = TABLE.get(&mut guard.token).take_woken(id.index()) {
            wake_at(guard, addr, 1);
        }
    }

    impl Futex {
        fn address(&'static self) -> usize {
            self.word.as_ptr() as usize
        }

        /// Blocks while the word holds `expected`, until woken or for `timeout`.
        pub fn wait(&'static self, expected: u32, timeout: Timeout) -> Result<(), FutexError> {
            wait_at(KernelGuard::lock(), self.address(), expected, timeout, ())
        }

        /// Wakes up to `count` waiters, most urgent first, and says how many there were. Safe
        /// from an interrupt handler.
        pub fn wake(&'static self, count: usize) -> usize {
            wake_at(&mut KernelGuard::lock(), self.address(), count)
        }
    }

    /// Blocks on a word that isn't a [`Futex`], for a driver below the kernel waiting on its interrupt.
    /// The word is the driver's, in a static, so its address stays put.
    #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
    pub(crate) fn wait_word(word: &AtomicU32, expected: u32, timeout: Timeout) -> Result<(), FutexError> {
        wait_at(KernelGuard::lock(), word.as_ptr() as usize, expected, timeout, ())
    }

    #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
    pub(crate) fn wake_word(word: &AtomicU32) -> usize {
        wake_at(&mut KernelGuard::lock(), word.as_ptr() as usize, WAKE_ALL)
    }

    #[cfg(CONFIG_USERSPACE)]
    use {crate::domain, hermes_abi::Error};

    /// A word is only ever named by a thread that can write to it, so a thread can't reach
    /// another domain's waiters unless the two domains have agreed to share that memory.
    #[cfg(CONFIG_USERSPACE)]
    fn check_word(guard: &mut KernelGuard, addr: usize) -> Result<(), Error> {
        let domain = thread::current_domain(guard).expect("a system call from a thread with no domain");
        if addr.is_multiple_of(align_of::<AtomicU32>())
            && domain::allows(&mut guard.token, domain, addr, size_of::<AtomicU32>(), true)
        {
            Ok(())
        } else {
            Err(Error::BadAddress)
        }
    }

    #[cfg(CONFIG_USERSPACE)]
    pub(crate) fn wait_from_user(addr: usize, expected: usize, timeout: Timeout) -> Result<usize, Error> {
        let expected = u32::try_from(expected).map_err(|_| Error::Invalid)?;
        // In memory for the look that decides if this goes to sleep, and not after that.
        let pin = crate::syscall::pin_buffer(addr, size_of::<AtomicU32>(), false)?;
        let mut guard = KernelGuard::lock();
        check_word(&mut guard, addr)?;
        match wait_at(guard, addr, expected, timeout, pin) {
            Ok(()) => Ok(0),
            Err(FutexError::ValueChanged) => Err(Error::Again),
            Err(FutexError::Wait(_)) => Err(Error::TimedOut),
        }
    }

    #[cfg(CONFIG_USERSPACE)]
    pub(crate) fn wake_from_user(addr: usize, count: usize) -> Result<usize, Error> {
        let mut guard = KernelGuard::lock();
        check_word(&mut guard, addr)?;
        Ok(wake_at(&mut guard, addr, count))
    }
}

#[cfg(not(CONFIG_MULTITHREADING))]
impl Futex {
    /// Waits while the word holds `expected`, until an interrupt handler wakes it, or for `timeout`.
    pub fn wait(&'static self, expected: u32, timeout: Timeout) -> Result<(), FutexError> {
        crate::sync::poll(timeout, |guard: &mut KernelGuard| {
            if core::mem::take(self.woken.get(&mut guard.token)) {
                Some(Ok(()))
            } else if self.word.load(Ordering::SeqCst) != expected {
                Some(Err(FutexError::ValueChanged))
            } else {
                None
            }
        })
        .map_err(FutexError::Wait)?
    }

    /// Ends a wait, for the one thing there is to wake. Says whether anything was waiting, as far
    /// as can be known, which is that it hasn't already been woken and not yet noticed.
    pub fn wake(&'static self, count: usize) -> usize {
        if count == 0 {
            return 0;
        }
        let mut guard = KernelGuard::lock();
        *self.woken.get(&mut guard.token) = true;
        1
    }
}
