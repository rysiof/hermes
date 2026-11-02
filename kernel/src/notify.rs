//! Telling someone an operation has finished, in whichever way suits them: Zephyr's `sys_notify`. Whoever
//! does the operation calls [`Notify::finalize`], once, and doesn't have to know how it's heard.
//!
//! ```ignore
//! static DONE: Notify = Notify::semaphore(&SEM);
//! DONE.start();
//! manager.request(&DONE);
//! SEM.take(Timeout::Forever)?;
//! let result = DONE.result();
//! ```

use crate::lock::{KCell, KernelGuard};
use crate::sync::Semaphore;

#[derive(Clone, Copy)]
enum How {
    /// Only by looking at the result.
    Spin,
    Callback(fn(&'static Notify, i32)),
    Semaphore(&'static Semaphore),
    #[cfg(CONFIG_POLL)]
    Signal(&'static crate::poll::PollSignal),
}

pub struct Notify {
    how: How,
    result: KCell<Option<i32>>,
}

impl Notify {
    /// Nothing happens: the caller keeps looking at [`Notify::result`].
    pub const fn spin() -> Self {
        Self::new(How::Spin)
    }

    /// `callback` runs in whatever context the operation finished in, which can be an interrupt handler,
    /// so it can't block. It's given the result.
    pub const fn callback(callback: fn(&'static Notify, i32)) -> Self {
        Self::new(How::Callback(callback))
    }

    pub const fn semaphore(semaphore: &'static Semaphore) -> Self {
        Self::new(How::Semaphore(semaphore))
    }

    /// The signal's raised, with the result.
    #[cfg(CONFIG_POLL)]
    pub const fn signal(signal: &'static crate::poll::PollSignal) -> Self {
        Self::new(How::Signal(signal))
    }

    const fn new(how: How) -> Self {
        Self {
            how,
            result: KCell::new(None),
        }
    }

    /// Makes it ready to be used again.
    pub fn start(&'static self) {
        let mut guard = KernelGuard::lock();
        *self.result.get(&mut guard.token) = None;
    }

    /// How the operation went, once it's over.
    pub fn result(&'static self) -> Option<i32> {
        let mut guard = KernelGuard::lock();
        *self.result.get(&mut guard.token)
    }

    /// The operation's over. Only the first call after [`Notify::start`] counts, and says true.
    pub fn finalize(&'static self, result: i32) -> bool {
        {
            let mut guard = KernelGuard::lock();
            let slot = self.result.get(&mut guard.token);
            if slot.is_some() {
                return false;
            }
            *slot = Some(result);
        }
        match self.how {
            How::Spin => {}
            How::Callback(callback) => callback(self, result),
            How::Semaphore(semaphore) => semaphore.give(),
            #[cfg(CONFIG_POLL)]
            How::Signal(signal) => signal.raise(result),
        }
        true
    }
}
