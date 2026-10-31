//! The decisions behind the kernel's synchronization primitives, with no blocking in them.
//!
//! Each of these says what should happen next: who to wake, what they get, what's left. The kernel
//! holds the state under its lock, does the blocking and applies the answers, so all the rules can
//! be compared against simple models on the host.

pub mod barrier;
pub mod event;
pub mod futex;
pub mod pi;
pub mod pool;
pub mod ring;
pub mod rwlock;
