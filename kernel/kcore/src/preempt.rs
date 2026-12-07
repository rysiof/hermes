//! Whether the CPU should move to another thread.

use crate::ThreadId;

/// What the kernel knows about the current thread when it reschedules.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Current {
    pub id: ThreadId,
    /// False if it just blocked, exited or was suspended.
    pub runnable: bool,
    /// Cooperative threads, and any thread holding the scheduler lock, keep the
    /// CPU until they give it up.
    pub may_be_preempted: bool,
}

/// Returns the thread to switch to, or `None` to stay put.
pub fn next_thread(current: Current, best: Option<ThreadId>, scheduler_preempts: bool) -> Option<ThreadId> {
    let best = best?;
    if best == current.id {
        return None;
    }
    if current.runnable && !(scheduler_preempts && current.may_be_preempted) {
        return None;
    }
    Some(best)
}

/// As [`next_thread`], where `best` may be a meta-IRQ thread (see [`crate::metairq`]), which takes the CPU
/// even from one that couldn't otherwise be preempted. With one CPU `best` is the scheduler's first, so it
/// outranks or is the current thread; what it has to beat is cooperation and the scheduler lock.
pub fn next_thread_metairq(
    current: Current,
    best: Option<ThreadId>,
    best_is_metairq: bool,
    scheduler_preempts: bool,
) -> Option<ThreadId> {
    if best_is_metairq {
        return next_thread(
            Current {
                may_be_preempted: true,
                ..current
            },
            best,
            true,
        );
    }
    next_thread(current, best, scheduler_preempts)
}

#[cfg(test)]
mod tests {
    use super::*;

    // verifies: HRM-SCHED-010
    #[test]
    fn a_meta_irq_takes_the_cpu_from_a_cooperative_thread() {
        assert_eq!(next_thread_metairq(cur(true, false), Some(B), true, true), Some(B));
        assert_eq!(next_thread_metairq(cur(true, false), Some(B), false, true), None);
        assert_eq!(next_thread_metairq(cur(true, true), Some(A), true, true), None);
    }

    const A: ThreadId = ThreadId(0);
    const B: ThreadId = ThreadId(1);

    fn cur(runnable: bool, may_be_preempted: bool) -> Current {
        Current {
            id: A,
            runnable,
            may_be_preempted,
        }
    }

    // verifies: HRM-SCHED-001
    #[test]
    fn stays_when_already_the_best() {
        assert_eq!(next_thread(cur(true, true), Some(A), true), None);
    }

    // verifies: HRM-SCHED-001
    #[test]
    fn preempts_when_allowed() {
        assert_eq!(next_thread(cur(true, true), Some(B), true), Some(B));
    }

    // verifies: HRM-SCHED-003
    #[test]
    fn cooperative_threads_keep_the_cpu() {
        assert_eq!(next_thread(cur(true, false), Some(B), true), None);
    }

    // verifies: HRM-SCHED-003
    #[test]
    fn cooperative_schedulers_never_preempt() {
        assert_eq!(next_thread(cur(true, true), Some(B), false), None);
    }

    // verifies: HRM-SCHED-001
    #[test]
    fn blocked_threads_always_give_way() {
        assert_eq!(next_thread(cur(false, false), Some(B), false), Some(B));
    }

    // verifies: HRM-SCHED-001
    #[test]
    fn nothing_runnable_means_no_switch() {
        assert_eq!(next_thread(cur(false, true), None, true), None);
    }
}
