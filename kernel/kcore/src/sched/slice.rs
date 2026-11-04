//! How long a thread's time slice is. The rule of precedence is here, and `Bitmap` is only told a number
//! each time a thread goes on the CPU, so a scheduler with this turned off carries none of it.

use crate::{Priority, ThreadId};

/// What decides the length of a slice, most specific first: the thread's own setting, then its priority
/// level's, then a default. A thread more urgent than `ceiling` isn't sliced at all unless it has a
/// setting of its own, which is `k_sched_time_slice_set`'s second argument.
pub struct SlicePolicy<const N: usize, const L: usize> {
    default_ticks: u32,
    ceiling: Priority,
    by_level: [Option<u32>; L],
    by_thread: [Option<u32>; N],
}

impl<const N: usize, const L: usize> SlicePolicy<N, L> {
    pub const fn new(default_ticks: u32, ceiling: Priority) -> Self {
        Self {
            default_ticks,
            ceiling,
            by_level: [None; L],
            by_thread: [None; N],
        }
    }

    /// The default for everyone, and the most urgent priority it applies to.
    pub fn set_default(&mut self, ticks: u32, ceiling: Priority) {
        self.default_ticks = ticks;
        self.ceiling = ceiling;
    }

    /// A slice for one priority level, or `None` to go back to the default. 0 is never sliced.
    pub fn set_level(&mut self, priority: Priority, ticks: Option<u32>) {
        self.by_level[priority as usize] = ticks;
    }

    /// A slice for one thread, or `None` to go back to its level's. 0 is never sliced.
    pub fn set_thread(&mut self, id: ThreadId, ticks: Option<u32>) {
        self.by_thread[id.index()] = ticks;
    }

    /// A slot's next thread starts from nothing.
    pub fn forget_thread(&mut self, id: ThreadId) {
        self.by_thread[id.index()] = None;
    }

    /// How long a thread gets at this priority, 0 meaning for as long as it likes. An inherited
    /// priority counts, as that's the level it's really competing at.
    pub fn ticks_for(&self, id: ThreadId, priority: Priority) -> u32 {
        if let Some(ticks) = self.by_thread[id.index()] {
            return ticks;
        }
        if let Some(ticks) = self.by_level[priority as usize] {
            return ticks;
        }
        if priority < self.ceiling { 0 } else { self.default_ticks }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: ThreadId = ThreadId(0);
    const B: ThreadId = ThreadId(1);

    // verifies: HRM-SCHED-004
    #[test]
    fn the_default_applies_from_the_ceiling_down() {
        let policy = SlicePolicy::<4, 8>::new(10, 3);
        assert_eq!(policy.ticks_for(A, 2), 0);
        assert_eq!(policy.ticks_for(A, 3), 10);
        assert_eq!(policy.ticks_for(A, 7), 10);
    }

    // verifies: HRM-SCHED-004
    #[test]
    fn a_level_beats_the_default_and_the_ceiling() {
        let mut policy = SlicePolicy::<4, 8>::new(10, 3);
        policy.set_level(1, Some(4));
        policy.set_level(5, Some(0));
        assert_eq!(policy.ticks_for(A, 1), 4);
        assert_eq!(policy.ticks_for(A, 5), 0);
        policy.set_level(5, None);
        assert_eq!(policy.ticks_for(A, 5), 10);
    }

    // verifies: HRM-SCHED-004
    #[test]
    fn a_thread_beats_its_level_and_only_for_itself() {
        let mut policy = SlicePolicy::<4, 8>::new(10, 3);
        policy.set_level(5, Some(4));
        policy.set_thread(A, Some(2));
        assert_eq!(policy.ticks_for(A, 5), 2);
        assert_eq!(policy.ticks_for(A, 0), 2);
        assert_eq!(policy.ticks_for(B, 5), 4);
        policy.forget_thread(A);
        assert_eq!(policy.ticks_for(A, 5), 4);
    }

    // verifies: HRM-SCHED-004
    #[test]
    fn the_default_can_be_changed_at_any_time() {
        let mut policy = SlicePolicy::<4, 8>::new(10, 3);
        policy.set_default(0, 0);
        assert_eq!(policy.ticks_for(A, 7), 0);
        policy.set_default(6, 7);
        assert_eq!(policy.ticks_for(A, 6), 0);
        assert_eq!(policy.ticks_for(A, 7), 6);
    }
}
