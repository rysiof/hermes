//! A pipe, after Zephyr's `modem_pipe`: bytes to and from a modem, whatever carries them. Reading never waits;
//! [`Pipe::readable`] is given when something arrives, for [`read`] to wait on.

use crate::sync::Semaphore;
use crate::time::{self, Timeout};

/// A byte stream to a modem: its UART, or a CMUX channel.
pub trait Pipe: Sync {
    /// Sends all of `data`, waiting for room if it must, and says how much went: less only if the pipe's
    /// closed.
    fn write(&self, data: &[u8]) -> usize;
    /// Takes what's arrived, as far as `buffer` goes, without waiting.
    fn read(&self, buffer: &mut [u8]) -> usize;
    /// Given each time something arrives.
    fn readable(&self) -> &'static Semaphore;
    /// Whether it can still carry anything.
    fn is_open(&self) -> bool {
        true
    }
}

/// Reads at least a byte, waiting up to `timeout` for one. Says how many: 0 if none came.
pub fn read(pipe: &dyn Pipe, buffer: &mut [u8], timeout: Timeout) -> usize {
    let deadline = Deadline::new(timeout);
    loop {
        let count = pipe.read(buffer);
        if count > 0 || deadline.passed() {
            return count;
        }
        if pipe.readable().take(deadline.remaining()).is_err() {
            return pipe.read(buffer);
        }
    }
}

/// When a [`Timeout`] given to something of several steps runs out, in ticks.
#[derive(Clone, Copy)]
pub(crate) struct Deadline(Option<u64>);

impl Deadline {
    pub(crate) fn new(timeout: Timeout) -> Self {
        Self(match timeout {
            Timeout::NoWait => Some(time::now()),
            Timeout::Forever => None,
            Timeout::Ticks(ticks) => Some(time::now().saturating_add(ticks)),
        })
    }

    pub(crate) fn remaining(self) -> Timeout {
        match self.0 {
            None => Timeout::Forever,
            Some(at) => match at.checked_sub(time::now()) {
                None | Some(0) => Timeout::NoWait,
                Some(ticks) => Timeout::Ticks(ticks),
            },
        }
    }

    pub(crate) fn passed(self) -> bool {
        self.0.is_some_and(|at| time::now() >= at)
    }
}

/// Throws away whatever has arrived and is still arriving, until the line's been quiet for `quiet_ms`.
pub fn drain(pipe: &dyn Pipe, quiet_ms: u64) {
    let mut scratch = [0; 64];
    let mut last = time::uptime_millis();
    while time::uptime_millis() - last < quiet_ms {
        if read(pipe, &mut scratch, Timeout::from_millis(quiet_ms)) > 0 {
            last = time::uptime_millis();
        }
    }
}
