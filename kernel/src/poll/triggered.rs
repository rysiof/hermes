//! Triggered work, Zephyr's `k_work_poll`: a work item submitted to its queue when one of a set of
//! [`PollEvent`]s is ready, or when its timeout runs out, whichever is first.
//!
//! ```ignore
//! static ON_DATA: TriggeredWork<2> = TriggeredWork::new(on_data);
//! ON_DATA.submit([PollEvent::semaphore(&ROOM), PollEvent::signal(&STOP)], Timeout::from_millis(100))?;
//!
//! fn on_data() {
//!     match ON_DATA.result() {
//!         Some(Ok(())) => { /* ON_DATA.events() says which */ }
//!         _ => { /* timed out */ }
//!     }
//! }
//! ```
//!
//! Its wait is in the same table as threads' polls, under a waiter of its own, and its timeout is one of
//! the work queues' (`CONFIG_MAX_DELAYABLE_WORK`), given it the first time. Whichever of an event, the
//! timeout or a cancel comes first under the kernel lock ends the wait, and the others find nothing to do:
//! `kcore::work::Triggered` has the rules. What the events say is looked at as the wait ends, and nothing
//! is taken, as for [`poll`](super::poll).

use super::*;
use crate::workq::{Delayed, Work, WorkQueue};
use hermes_kcore::work::{Outcome, Resubmit, Triggered};

/// Why a triggered work item couldn't be submitted or cancelled.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TriggerError {
    /// It's waiting for, or queued on, another queue: Zephyr's `-EADDRINUSE`.
    InUse,
    /// Its wait has ended and it's queued, not yet running: `-EINVAL`. Its handler can submit it again.
    Busy,
    /// A cancel found no wait to end: `-EINVAL`.
    NotWaiting,
    /// `CONFIG_POLL_MAX_REGISTERED` is too few for everything being waited for right now. Nothing changed.
    TooMany,
}

struct Inner<const N: usize> {
    trigger: Triggered<usize>,
    queue: Option<&'static WorkQueue>,
    events: Option<[PollEvent; N]>,
}

/// A work item that runs once one of `N` poll events is ready, or its timeout has run out. Declare it in
/// a static.
pub struct TriggeredWork<const N: usize> {
    work: Work,
    inner: KCell<Inner<N>>,
    slot: KCell<Option<usize>>,
}

fn queue_key(queue: &'static WorkQueue) -> usize {
    core::ptr::from_ref(queue) as usize
}

impl<const N: usize> TriggeredWork<N> {
    pub const fn new(handler: fn()) -> Self {
        Self {
            work: Work::new(handler),
            inner: KCell::new(Inner {
                trigger: Triggered::new(),
                queue: None,
                events: None,
            }),
            slot: KCell::new(None),
        }
    }

    /// [`TriggeredWork::submit_to`] the system queue: `k_work_poll_submit`.
    pub fn submit(&'static self, events: [PollEvent; N], timeout: Timeout) -> Result<(), TriggerError> {
        self.submit_to(crate::workq::system_queue(), events, timeout)
    }

    /// Waits for any of `events`, for up to `timeout`, without blocking the caller, then submits the work
    /// to `queue`: `k_work_poll_submit_to_queue`. If one is ready already, or with `NoWait`, it's submitted
    /// now. A wait already going on this queue is replaced. Safe from interrupt handlers.
    pub fn submit_to(
        &'static self,
        queue: &'static WorkQueue,
        mut events: [PollEvent; N],
        timeout: Timeout,
    ) -> Result<(), TriggerError> {
        let mut guard = KernelGuard::lock();
        let slot = crate::workq::delay_slot(&mut guard, self, &self.slot);
        let queued_on = self.work.queued_on(&mut guard).map(queue_key);
        // Tried on a copy, so that running out of room further down leaves things as they were.
        let mut trigger = self.inner.get(&mut guard.token).trigger;
        let resubmit = trigger
            .submit(queue_key(queue), queued_on)
            .map_err(|error| match error {
                hermes_kcore::work::TriggerError::InUse => TriggerError::InUse,
                hermes_kcore::work::TriggerError::Busy => TriggerError::Busy,
            })?;
        let ready = look_at_all(&mut events, &mut guard.token) > 0;
        if !ready && timeout != Timeout::NoWait {
            // All or nothing: without room, the wait it had goes on as it was.
            TABLE
                .get(&mut guard.token)
                .replace(Waiter::Work(slot), events.iter().map(PollEvent::registration))
                .map_err(|_| TriggerError::TooMany)?;
        } else if resubmit == Resubmit::Replaced {
            TABLE.get(&mut guard.token).remove_thread(Waiter::Work(slot));
        }
        // The last wait's timeout, if there was one, is now never wanted.
        crate::workq::cancel_delay(&mut guard, slot);
        let inner = self.inner.get(&mut guard.token);
        inner.trigger = trigger;
        inner.events = Some(events);
        inner.queue = Some(queue);
        if ready || timeout == Timeout::NoWait {
            let outcome = if ready { Outcome::Ready } else { Outcome::TimedOut };
            inner.trigger.fire(outcome);
            // In the same hold of the lock, so that nothing can come between the wait's end and the work.
            self.work.submit_locked(queue, &mut guard);
            return Ok(());
        }
        if let Timeout::Ticks(ticks) = timeout {
            crate::workq::arm_delay(&mut guard, slot, ticks);
        }
        Ok(())
    }

    /// Ends a wait without running anything: `k_work_poll_cancel`. Once the wait has ended, by an event or
    /// the timeout, it's too late, and the work is the queue's: [`TriggerError::NotWaiting`].
    pub fn cancel(&'static self) -> Result<(), TriggerError> {
        let mut guard = KernelGuard::lock();
        if !self.inner.get(&mut guard.token).trigger.cancel() {
            return Err(TriggerError::NotWaiting);
        }
        let slot = self.slot.get(&mut guard.token).expect("a wait has a timeout slot");
        Self::unregister(&mut guard, slot);
        Ok(())
    }

    /// How the last wait ended: `Some(Ok(()))` for an event, `Some(Err(PollError::TimedOut))` for the
    /// timeout or a `NoWait` with nothing ready, and `None` while it's still going or there's been none.
    pub fn result(&'static self) -> Option<Result<(), PollError>> {
        let mut guard = KernelGuard::lock();
        match self.inner.get(&mut guard.token).trigger.outcome() {
            Outcome::InProgress => None,
            Outcome::Ready => Some(Ok(())),
            Outcome::TimedOut => Some(Err(PollError::TimedOut)),
        }
    }

    /// The events of the last wait, as they were found when it ended.
    pub fn events(&'static self) -> Option<[PollEvent; N]> {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).events
    }

    /// True while it's waiting for its events.
    pub fn is_waiting(&'static self) -> bool {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).trigger.is_waiting()
    }

    fn unregister(guard: &mut KernelGuard, slot: usize) {
        TABLE.get(&mut guard.token).remove_thread(Waiter::Work(slot));
        crate::workq::cancel_delay(guard, slot);
    }

    /// Ends the wait with `outcome`, if nothing has yet, and submits the work.
    fn fire(&'static self, outcome: Outcome) {
        let mut guard = KernelGuard::lock();
        let inner = self.inner.get(&mut guard.token);
        if inner.trigger.fire(outcome).is_none() {
            return;
        }
        let queue = inner.queue.expect("a wait has a queue");
        let mut events = inner.events;
        let slot = self.slot.get(&mut guard.token).expect("a wait has a timeout slot");
        Self::unregister(&mut guard, slot);
        if let Some(events) = events.as_mut() {
            look_at_all(events, &mut guard.token);
        }
        self.inner.get(&mut guard.token).events = events;
        // In the same hold of the lock: a submit in between would start another wait and reset the result.
        self.work.submit_locked(queue, &mut guard);
    }
}

impl<const N: usize> Delayed for TriggeredWork<N> {
    fn expired(&'static self) {
        self.fire(Outcome::TimedOut);
    }

    fn triggered(&'static self) {
        self.fire(Outcome::Ready);
    }
}
