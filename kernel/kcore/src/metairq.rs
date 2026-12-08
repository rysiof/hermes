//! Meta-IRQ threads, Zephyr's `NUM_METAIRQ_PRIORITIES`: the most urgent priorities, inside the cooperative
//! band, whose threads take the CPU even from a cooperative thread or one holding the scheduler lock, as an
//! interrupt would. They're for bottom halves that must finish before anything else of the application's
//! runs on that CPU.
//!
//! A cooperative thread was promised that only it gives up its CPU, and a meta-IRQ breaks that promise
//! only for itself. So the CPU remembers which cooperative (or locked) thread a meta-IRQ took it from, and
//! once no meta-IRQ wants the CPU any more, it goes back to that thread, rather than to whatever is most
//! urgent by then (Zephyr's `metairq_preempted`, in `kernel/include/metairq.h`). A thread that's no longer
//! ready, suspended or finished say, can't be gone back to, and the record is dropped.
//!
//! These are the rules alone, with no kernel in them: [`Held`] is a CPU's record, and the kernel tells it
//! of each switch and asks it before each choice.

use crate::{Priority, ThreadId};

/// Whether a thread at `priority` is a meta-IRQ thread, with `levels` meta-IRQ priorities.
pub const fn is_metairq(priority: Priority, levels: Priority) -> bool {
    priority < levels
}

/// The thread a meta-IRQ took a CPU from, which that CPU owes a return to. One per CPU.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Held(Option<ThreadId>);

/// The thread a CPU is leaving, as far as a meta-IRQ's record goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Leaving {
    pub id: ThreadId,
    /// It could have been preempted anyway: not cooperative, and not under the scheduler lock.
    pub preemptible: bool,
    pub metairq: bool,
}

impl Held {
    pub const fn new() -> Self {
        Self(None)
    }

    /// The thread owed a return, if any.
    pub const fn thread(self) -> Option<ThreadId> {
        self.0
    }

    /// What the CPU should consider in place of `best`, the scheduler's choice: the thread it owes a return
    /// to, unless a meta-IRQ still wants the CPU. `ready` says whether that thread can still run here, and
    /// if it can't, it's forgotten.
    pub fn recover(
        &mut self,
        best: Option<ThreadId>,
        best_is_metairq: bool,
        ready: impl FnOnce(ThreadId) -> bool,
    ) -> Option<ThreadId> {
        let Some(held) = self.0 else {
            return best;
        };
        if best.is_some() && best_is_metairq {
            return best;
        }
        if ready(held) {
            return Some(held);
        }
        self.0 = None;
        best
    }

    /// The CPU is switching from `from` to a thread that is a meta-IRQ thread or not. A meta-IRQ taking the
    /// CPU from a thread that couldn't otherwise have lost it starts a debt; anything else that isn't a
    /// meta-IRQ coming in ends it, as that's the return, or what's come instead of a thread that can't run.
    pub fn on_switch(&mut self, from: Option<Leaving>, to_is_metairq: bool) {
        if to_is_metairq {
            if let Some(from) = from
                && !from.metairq
                && !from.preemptible
            {
                self.0 = Some(from.id);
            }
        } else {
            self.0 = None;
        }
    }

    /// The thread is going for good, or for a while: it's not owed anything.
    pub fn forget(&mut self, id: ThreadId) {
        if self.0 == Some(id) {
            self.0 = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOP: ThreadId = ThreadId(1);
    const META: ThreadId = ThreadId(2);
    const OTHER: ThreadId = ThreadId(3);

    fn leaving(id: ThreadId, preemptible: bool, metairq: bool) -> Option<Leaving> {
        Some(Leaving {
            id,
            preemptible,
            metairq,
        })
    }

    // verifies: HRM-SCHED-010
    #[test]
    fn only_the_most_urgent_levels_are_meta_irqs() {
        assert!(is_metairq(0, 2));
        assert!(is_metairq(1, 2));
        assert!(!is_metairq(2, 2));
        assert!(!is_metairq(0, 0));
    }

    // verifies: HRM-SCHED-010
    #[test]
    fn a_cooperative_thread_taken_from_is_gone_back_to_before_anything_better() {
        let mut held = Held::new();
        held.on_switch(leaving(COOP, false, false), true);
        assert_eq!(held.thread(), Some(COOP));
        // While a meta-IRQ wants the CPU, that's what it gets.
        assert_eq!(held.recover(Some(META), true, |_| true), Some(META));
        // Then back to the cooperative thread, not the better one that's come along meanwhile.
        assert_eq!(held.recover(Some(OTHER), false, |_| true), Some(COOP));
        assert_eq!(held.recover(None, false, |_| true), Some(COOP));
        held.on_switch(leaving(META, false, true), false);
        assert_eq!(held.thread(), None, "paid back");
        assert_eq!(held.recover(Some(OTHER), false, |_| true), Some(OTHER));
    }

    // verifies: HRM-SCHED-010
    #[test]
    fn a_thread_that_could_be_preempted_anyway_is_owed_nothing() {
        let mut held = Held::new();
        held.on_switch(leaving(OTHER, true, false), true);
        assert_eq!(held.thread(), None);
        held.on_switch(None, true);
        assert_eq!(held.thread(), None);
    }

    // verifies: HRM-SCHED-010
    #[test]
    fn one_meta_irq_taking_over_from_another_keeps_the_debt() {
        let mut held = Held::new();
        held.on_switch(leaving(COOP, false, false), true);
        // A more urgent meta-IRQ preempts the first: it's not owed anything, and the first debt stands.
        held.on_switch(leaving(META, false, true), true);
        assert_eq!(held.thread(), Some(COOP));
    }

    // verifies: HRM-SCHED-010
    #[test]
    fn a_thread_that_cant_run_is_forgotten() {
        let mut held = Held::new();
        held.on_switch(leaving(COOP, false, false), true);
        assert_eq!(held.recover(Some(OTHER), false, |_| false), Some(OTHER));
        assert_eq!(held.thread(), None);
        held.on_switch(leaving(COOP, false, false), true);
        held.forget(OTHER);
        assert_eq!(held.thread(), Some(COOP));
        held.forget(COOP);
        assert_eq!(held.thread(), None);
    }
}
