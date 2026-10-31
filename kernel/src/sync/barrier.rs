//! Barriers: a fixed number of threads meet, and none goes on until all have arrived.
//!
//! There's no single-threaded version, because one thread has nobody to meet.

use crate::lock::{KCell, KernelGuard};
use crate::sync::WaitError;
use crate::thread::{self, WaitList};
use crate::time::Timeout;
use hermes_kcore::sync::barrier::{Abandon, Arrival, BarrierCount};

/// Who a thread turned out to be at the meeting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarrierRole {
    /// The last to arrive, which is one per round, and handy for doing what comes between rounds.
    Last,
    Waited,
}

/// A place for `parties` threads to meet, which can be used over and over.
pub struct Barrier {
    count: KCell<BarrierCount>,
    waiters: KCell<WaitList>,
}

impl Barrier {
    /// A barrier for this many threads. Zero fails to compile in a static.
    pub const fn new(parties: u32) -> Self {
        Self {
            count: KCell::new(BarrierCount::new(parties)),
            waiters: KCell::new(WaitList::new()),
        }
    }

    /// Waits for the others. If this times out, or with `NoWait` doesn't find them all here, it's
    /// no longer counted, and the round needs someone else to take its place.
    pub fn wait(&'static self, timeout: Timeout) -> Result<BarrierRole, WaitError> {
        let mut guard = KernelGuard::lock();
        match self.count.get(&mut guard.token).arrive() {
            Arrival::Last => {
                let waiters = self.waiters.get(&mut guard.token) as *mut WaitList;
                // SAFETY: from a live KCell, with the lock held.
                thread::kernel(&mut guard).wake_all(unsafe { &mut *waiters });
                thread::reschedule_unless_isr();
                Ok(BarrierRole::Last)
            }
            Arrival::Wait { round } => match thread::wait(guard, &self.waiters, timeout) {
                Ok(()) => Ok(BarrierRole::Waited),
                Err(error) => {
                    // Its timeout can have come just before the last arrival, which counted it,
                    // while it was waiting for the CPU to find that out.
                    let mut guard = KernelGuard::lock();
                    match self.count.get(&mut guard.token).abandon(round) {
                        Abandon::Left => Err(error),
                        Abandon::RoundFinished => Ok(BarrierRole::Waited),
                    }
                }
            },
        }
    }

    /// How many threads are waiting here now.
    pub fn arrived(&'static self) -> u32 {
        let mut guard = KernelGuard::lock();
        self.count.get(&mut guard.token).arrived()
    }
}
