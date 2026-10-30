//! The work item state machine.
//!
//! ```text
//!            submit                 start
//!    Idle ───────────► Queued ───────────────► Running ──── finish ───► Idle
//!     ▲                  │  cancel               │  submit
//!     └──────────────────┘                       ▼
//!                                         Requeued ─ finish ─► Queued
//! ```
//!
//! Transitions report what the caller must do with the queue, so the rules live
//! here and can be tested exhaustively while the kernel handles the actual lists.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WorkState {
    Idle,
    Queued,
    Running,
    /// Running, and submitted again since it started.
    Requeued,
}

/// Result of [`WorkState::submit`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Submit {
    /// The caller must put the item on a queue.
    Enqueue,
    /// Already on a queue. Nothing to do.
    AlreadyQueued,
    /// Will run once more after the current run finishes.
    WillRerun,
}

/// Result of [`WorkState::cancel`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cancel {
    /// Wasn't queued or running.
    NotPending,
    /// The caller must take the item off its queue.
    Dequeue,
    /// The handler is running. A synchronous cancel must wait for it to finish.
    Running,
}

impl WorkState {
    pub fn submit(&mut self) -> Submit {
        match self {
            Self::Idle => {
                *self = Self::Queued;
                Submit::Enqueue
            }
            Self::Queued => Submit::AlreadyQueued,
            Self::Running => {
                *self = Self::Requeued;
                Submit::WillRerun
            }
            Self::Requeued => Submit::WillRerun,
        }
    }

    /// The queue's thread has dequeued the item and is about to run its handler.
    pub fn start(&mut self) {
        assert!(*self == Self::Queued, "started a work item that wasn't queued");
        *self = Self::Running;
    }

    /// The handler returned. True means the caller must put the item back on a queue.
    pub fn finish(&mut self) -> bool {
        match self {
            Self::Running => {
                *self = Self::Idle;
                false
            }
            Self::Requeued => {
                *self = Self::Queued;
                true
            }
            _ => panic!("finished a work item that wasn't running"),
        }
    }

    pub fn cancel(&mut self) -> Cancel {
        match self {
            Self::Idle => Cancel::NotPending,
            Self::Queued => {
                *self = Self::Idle;
                Cancel::Dequeue
            }
            Self::Running => Cancel::Running,
            // Drops the pending rerun; the current run still has to finish.
            Self::Requeued => {
                *self = Self::Running;
                Cancel::Running
            }
        }
    }

    pub fn is_pending(self) -> bool {
        self != Self::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_cycle() {
        let mut w = WorkState::Idle;
        assert_eq!(w.submit(), Submit::Enqueue);
        w.start();
        assert!(!w.finish());
        assert_eq!(w, WorkState::Idle);
    }

    #[test]
    fn submitting_a_queued_item_changes_nothing() {
        let mut w = WorkState::Queued;
        assert_eq!(w.submit(), Submit::AlreadyQueued);
        assert_eq!(w, WorkState::Queued);
    }

    #[test]
    fn submitting_while_running_reruns_exactly_once() {
        let mut w = WorkState::Running;
        assert_eq!(w.submit(), Submit::WillRerun);
        assert_eq!(w.submit(), Submit::WillRerun);
        assert!(w.finish());
        assert_eq!(w, WorkState::Queued);
        w.start();
        assert!(!w.finish());
        assert_eq!(w, WorkState::Idle);
    }

    #[test]
    fn cancel_in_every_state() {
        let mut w = WorkState::Idle;
        assert_eq!(w.cancel(), Cancel::NotPending);

        let mut w = WorkState::Queued;
        assert_eq!(w.cancel(), Cancel::Dequeue);
        assert_eq!(w, WorkState::Idle);

        let mut w = WorkState::Running;
        assert_eq!(w.cancel(), Cancel::Running);
        assert_eq!(w, WorkState::Running);

        let mut w = WorkState::Requeued;
        assert_eq!(w.cancel(), Cancel::Running);
        assert!(!w.finish(), "cancel drops the pending rerun");
    }

    #[test]
    #[should_panic(expected = "wasn't queued")]
    fn starting_an_idle_item_panics() {
        WorkState::Idle.start();
    }

    #[test]
    #[should_panic(expected = "wasn't running")]
    fn finishing_an_idle_item_panics() {
        WorkState::Idle.finish();
    }
}
