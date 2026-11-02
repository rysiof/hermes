//! Scheduler implementations.
//!
//! A scheduler is pure data over thread IDs. The running thread stays in the
//! structure; [`Scheduler::peek`] names whichever runnable thread should be on the
//! CPU. The kernel selects one implementation at compile time with a type alias, so
//! calls monomorphize and nothing here is ever behind a vtable.

mod bitmap;
mod edf;
mod fifo;
pub mod slice;

pub use bitmap::Bitmap;
pub use edf::Edf;
pub use fifo::Fifo;

use crate::{ThreadId, ThreadParams};

pub trait Scheduler {
    /// Whether a runnable thread can take the CPU from one that hasn't yielded.
    const PREEMPTIVE: bool;

    /// Makes a thread runnable. It must not be runnable already.
    fn insert(&mut self, id: ThreadId, params: ThreadParams);
    /// Makes a thread not runnable. It must be runnable.
    fn remove(&mut self, id: ThreadId);
    /// The best runnable thread.
    fn peek(&self) -> Option<ThreadId>;
    /// Moves a runnable thread behind its equals. Used by yield and slice expiry.
    fn rotate(&mut self, id: ThreadId);
    /// Changes a runnable thread's parameters, as priority inheritance does.
    fn update(&mut self, id: ThreadId, params: ThreadParams);
    /// Accounts `elapsed` ticks of CPU to `current`. True means its slice ran out.
    fn on_tick(&mut self, current: ThreadId, elapsed: u32) -> bool;
    /// Called when `current` gets the CPU, so it starts with a fresh slice.
    fn on_switch(&mut self, current: ThreadId);

    /// The first runnable thread that `eligible` accepts, in the order [`Scheduler::peek`] goes by. It's
    /// what several CPUs use, each looking for one that isn't running on another.
    fn first_where(&self, eligible: impl FnMut(ThreadId) -> bool) -> Option<ThreadId>;
    /// Whether a thread with these parameters takes the CPU from one with those. Never, where threads
    /// have to give it up, and not for an equal.
    fn outranks(thread: ThreadParams, other: ThreadParams) -> bool;
    /// How long this scheduler lets a thread run among its peers, in ticks. Zero for no limit.
    fn slice_ticks(&self) -> u32 {
        0
    }
    /// Whether anything else is at the level of `id`, a runnable thread, so that a slice means anything.
    fn has_peers(&self, _id: ThreadId) -> bool {
        false
    }
}

#[cfg(test)]
mod conformance;
