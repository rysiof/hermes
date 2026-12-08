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

/// How a triggered work item's wait ended: Zephyr's `poll_result`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// Still waiting, or never submitted: `-EINPROGRESS`.
    InProgress,
    /// One of its events was ready: 0.
    Ready,
    /// Its timeout ran out first, or it was submitted with `NoWait` and nothing was ready: `-EAGAIN`.
    TimedOut,
}

/// Why a triggered work item couldn't be submitted again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TriggerError {
    /// It's waiting for, or queued on, another queue: `-EADDRINUSE`.
    InUse,
    /// Its wait has ended and it's queued, not yet running, on this queue: `-EINVAL`. Once its handler
    /// has started it can be submitted again, from the handler too.
    Busy,
}

/// What a submit leaves for the caller to do before it registers the new wait.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resubmit {
    /// Nothing was going on.
    Fresh,
    /// It was waiting already, on this queue: that wait's registrations and timeout have to go first.
    Replaced,
}

/// A triggered work item, `k_work_poll`: work that's submitted to a queue when one of a set of poll
/// events is ready, or its timeout runs out, whichever is first. Exactly one of those wins, and it's
/// whoever calls [`Triggered::fire`] first, as everything here is done under one lock.
///
/// `Q` names a queue: the kernel uses its address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Triggered<Q> {
    waiting_on: Option<Q>,
    outcome: Outcome,
}

impl<Q: Copy + Eq> Triggered<Q> {
    pub const fn new() -> Self {
        Self {
            waiting_on: None,
            outcome: Outcome::InProgress,
        }
    }

    /// Starts a wait that ends on `queue`. `queued_on` is where the work item itself is queued and
    /// not yet running, if it is.
    pub fn submit(&mut self, queue: Q, queued_on: Option<Q>) -> Result<Resubmit, TriggerError> {
        let resubmit = match (self.waiting_on, queued_on) {
            (Some(waiting), _) if waiting != queue => return Err(TriggerError::InUse),
            (Some(_), _) => Resubmit::Replaced,
            (None, Some(queued)) if queued != queue => return Err(TriggerError::InUse),
            (None, Some(_)) => return Err(TriggerError::Busy),
            (None, None) => Resubmit::Fresh,
        };
        self.waiting_on = Some(queue);
        self.outcome = Outcome::InProgress;
        Ok(resubmit)
    }

    /// Ends the wait with `outcome`, if it's still going: the queue to submit the work to. `None` means
    /// it had already ended, by the other way or a cancel, and this is too late to count.
    pub fn fire(&mut self, outcome: Outcome) -> Option<Q> {
        let queue = self.waiting_on.take()?;
        self.outcome = outcome;
        Some(queue)
    }

    /// Ends the wait without submitting anything. False if there was no wait to end.
    pub fn cancel(&mut self) -> bool {
        self.waiting_on.take().is_some()
    }

    pub const fn is_waiting(&self) -> bool {
        self.waiting_on.is_some()
    }

    pub const fn outcome(&self) -> Outcome {
        self.outcome
    }
}

impl<Q: Copy + Eq> Default for Triggered<Q> {
    fn default() -> Self {
        Self::new()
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

    #[test]
    fn a_trigger_fires_once_whichever_way_comes_first() {
        let mut t = Triggered::<u8>::new();
        assert_eq!(t.outcome(), Outcome::InProgress);
        assert_eq!(t.submit(1, None), Ok(Resubmit::Fresh));
        assert!(t.is_waiting());
        assert_eq!(t.fire(Outcome::Ready), Some(1));
        assert_eq!(t.fire(Outcome::TimedOut), None, "the timeout came too late");
        assert_eq!(t.outcome(), Outcome::Ready);
        assert!(!t.cancel(), "nothing to cancel once it's fired");

        assert_eq!(t.submit(1, None), Ok(Resubmit::Fresh));
        assert_eq!(
            t.outcome(),
            Outcome::InProgress,
            "a new wait forgets the last one's end"
        );
        assert_eq!(t.fire(Outcome::TimedOut), Some(1));
        assert_eq!(t.fire(Outcome::Ready), None);
        assert_eq!(t.outcome(), Outcome::TimedOut);
    }

    #[test]
    fn a_cancelled_trigger_never_fires() {
        let mut t = Triggered::<u8>::new();
        assert!(!t.cancel());
        t.submit(1, None).unwrap();
        assert!(t.cancel());
        assert_eq!(t.fire(Outcome::Ready), None);
        assert_eq!(t.fire(Outcome::TimedOut), None);
        assert!(!t.is_waiting());
    }

    #[test]
    fn submitting_again_replaces_a_wait_on_the_same_queue_only() {
        let mut t = Triggered::<u8>::new();
        t.submit(1, None).unwrap();
        assert_eq!(t.submit(2, None), Err(TriggerError::InUse));
        assert_eq!(t.submit(1, None), Ok(Resubmit::Replaced));
        assert_eq!(t.fire(Outcome::Ready), Some(1));
        // Fired and queued, not yet run.
        assert_eq!(t.submit(1, Some(1)), Err(TriggerError::Busy));
        assert_eq!(t.submit(2, Some(1)), Err(TriggerError::InUse));
        // Its handler has started, so it's free.
        assert_eq!(t.submit(2, None), Ok(Resubmit::Fresh));
        assert_eq!(t.fire(Outcome::Ready), Some(2));
    }
}
