//! Pipes: a stream of bytes between threads, with no message boundaries.

use crate::lock::{KCell, KernelGuard};
use crate::sync::WaitError;
use crate::time::Timeout;
use hermes_kcore::sync::ring::Ring;

/// The most bytes moved with interrupts masked at a time, so a long transfer can't hold everything
/// else up, and an interrupt handler or a more urgent thread can get a word in.
const CHUNK: usize = 64;

/// A stream of bytes through a buffer of `N`. Pieces of writes by different threads can be
/// interleaved, so with several writers, each should do its own framing.
pub struct Pipe<const N: usize> {
    ring: KCell<Ring<u8, N>>,
    #[cfg(CONFIG_MULTITHREADING)]
    readers: KCell<crate::thread::WaitList>,
    #[cfg(CONFIG_MULTITHREADING)]
    writers: KCell<crate::thread::WaitList>,
}

impl<const N: usize> Pipe<N> {
    pub const fn new() -> Self {
        assert!(N > 0, "a pipe needs room for a byte");
        Self {
            ring: KCell::new(Ring::new(0)),
            #[cfg(CONFIG_MULTITHREADING)]
            readers: KCell::new(crate::thread::WaitList::new()),
            #[cfg(CONFIG_MULTITHREADING)]
            writers: KCell::new(crate::thread::WaitList::new()),
        }
    }

    /// How many bytes it holds now.
    pub fn len(&'static self) -> usize {
        let mut guard = KernelGuard::lock();
        self.ring.get(&mut guard.token).len()
    }

    pub fn is_empty(&'static self) -> bool {
        self.len() == 0
    }

    /// Throws away what it holds, which makes room for writers.
    pub fn reset(&'static self) {
        let mut guard = KernelGuard::lock();
        self.ring.get(&mut guard.token).clear();
        self.wake_writers(&mut guard);
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn wake_writers(&'static self, guard: &mut KernelGuard) {
        let writers = self.writers.get(&mut guard.token) as *mut crate::thread::WaitList;
        // SAFETY: from a live KCell, with the lock held.
        if crate::thread::kernel(guard).wake_all(unsafe { &mut *writers }) > 0 {
            crate::thread::reschedule_unless_isr();
        }
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn wake_writers(&'static self, _guard: &mut KernelGuard) {}

    #[cfg(CONFIG_MULTITHREADING)]
    fn wake_readers(&'static self, guard: &mut KernelGuard) {
        let readers = self.readers.get(&mut guard.token) as *mut crate::thread::WaitList;
        // SAFETY: from a live KCell, with the lock held.
        if crate::thread::kernel(guard).wake_all(unsafe { &mut *readers }) > 0 {
            crate::thread::reschedule_unless_isr();
        }
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn wake_readers(&'static self, _guard: &mut KernelGuard) {}

    fn write_chunk(&'static self, guard: &mut KernelGuard, data: &[u8]) -> usize {
        let count = self.ring.get(&mut guard.token).write(&data[..data.len().min(CHUNK)]);
        if count > 0 {
            self.wake_readers(guard);
        }
        count
    }

    fn read_chunk(&'static self, guard: &mut KernelGuard, out: &mut [u8]) -> usize {
        let limit = out.len().min(CHUNK);
        let count = self.ring.get(&mut guard.token).read(&mut out[..limit]);
        if count > 0 {
            self.wake_writers(guard);
        }
        count
    }

    /// Writes all of `data`, waiting up to `timeout` in all for room. Comes back with however much
    /// it managed, which is only an error if that was nothing.
    pub fn write(&'static self, data: &[u8], timeout: Timeout) -> Result<usize, WaitError> {
        let waited = self.write_waiting(data, timeout);
        match waited {
            (0, Err(error)) if !data.is_empty() => Err(error),
            (written, _) => Ok(written),
        }
    }

    /// Reads at least one byte, waiting up to `timeout` for one, and as many more as are there and
    /// fit. Only an empty `out` returns zero.
    pub fn read(&'static self, out: &mut [u8], timeout: Timeout) -> Result<usize, WaitError> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut total = self.read_waiting(out, timeout)?;
        // What came with the first piece.
        while total < out.len() {
            let mut guard = KernelGuard::lock();
            let more = self.read_chunk(&mut guard, &mut out[total..]);
            if more == 0 {
                break;
            }
            total += more;
        }
        Ok(total)
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn write_waiting(&'static self, data: &[u8], timeout: Timeout) -> (usize, Result<(), WaitError>) {
        let deadline = Deadline::new(timeout);
        let mut written = 0;
        while written < data.len() {
            let mut guard = KernelGuard::lock();
            let count = self.write_chunk(&mut guard, &data[written..]);
            written += count;
            if count == 0
                && let Err(error) = crate::thread::wait(guard, &self.writers, deadline.remaining())
            {
                return (written, Err(error));
            }
        }
        (written, Ok(()))
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn read_waiting(&'static self, out: &mut [u8], timeout: Timeout) -> Result<usize, WaitError> {
        let deadline = Deadline::new(timeout);
        loop {
            let mut guard = KernelGuard::lock();
            let count = self.read_chunk(&mut guard, out);
            if count > 0 {
                return Ok(count);
            }
            crate::thread::wait(guard, &self.readers, deadline.remaining())?;
        }
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn write_waiting(&'static self, data: &[u8], timeout: Timeout) -> (usize, Result<(), WaitError>) {
        let mut written = 0;
        let result = crate::sync::poll(timeout, |guard| {
            written += self.write_chunk(guard, &data[written..]);
            (written == data.len()).then_some(())
        });
        (written, result)
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn read_waiting(&'static self, out: &mut [u8], timeout: Timeout) -> Result<usize, WaitError> {
        crate::sync::poll(timeout, |guard| {
            let count = self.read_chunk(guard, out);
            (count > 0).then_some(count)
        })
    }
}

impl<const N: usize> Default for Pipe<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// How long is left of a timeout that's waited for repeatedly.
#[cfg(CONFIG_MULTITHREADING)]
struct Deadline {
    timeout: Timeout,
    start: u64,
}

#[cfg(CONFIG_MULTITHREADING)]
impl Deadline {
    fn new(timeout: Timeout) -> Self {
        Self {
            timeout,
            start: crate::time::now(),
        }
    }

    fn remaining(&self) -> Timeout {
        match self.timeout {
            Timeout::Ticks(ticks) => {
                let elapsed = crate::time::now().saturating_sub(self.start);
                // A wait always has at least a tick, and ends by timing out, which is what
                // someone having waited for all of it should be told.
                Timeout::Ticks(ticks.saturating_sub(elapsed).max(1))
            }
            other => other,
        }
    }
}
