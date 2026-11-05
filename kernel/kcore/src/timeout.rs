//! Pending timeouts, sorted by deadline.
//!
//! Entries are identified by a small integer the kernel assigns; it reserves one
//! per thread for sleeps and blocking calls, and more for delayable work and timers.

use crate::Instant;
use crate::ThreadId;
use crate::list::{IdList, Links};

/// Identifies a timeout slot. Shares its index space with nothing else, but reuses
/// the list machinery, hence the conversion to [`ThreadId`] internally.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TimeoutId(pub u16);

impl TimeoutId {
    const fn slot(self) -> ThreadId {
        ThreadId(self.0)
    }
}

pub struct TimeoutQueue<const N: usize> {
    links: Links<N>,
    list: IdList,
    deadlines: [Instant; N],
}

impl<const N: usize> TimeoutQueue<N> {
    pub const fn new() -> Self {
        Self {
            links: Links::new(),
            list: IdList::new(),
            deadlines: [0; N],
        }
    }

    pub const fn is_pending(&self, id: TimeoutId) -> bool {
        self.links.is_linked(id.slot())
    }

    /// Arms `id` for `deadline`, replacing any deadline it already had. Equal
    /// deadlines fire in the order they were armed.
    pub fn arm(&mut self, id: TimeoutId, deadline: Instant) {
        self.cancel(id);
        self.deadlines[id.0 as usize] = deadline;
        let deadlines = &self.deadlines;
        self.list
            .insert_ordered(&mut self.links, id.slot(), |other| deadlines[other.index()] > deadline);
    }

    /// Disarms `id`. Returns whether it was pending.
    pub fn cancel(&mut self, id: TimeoutId) -> bool {
        if !self.is_pending(id) {
            return false;
        }
        self.list.remove(&mut self.links, id.slot());
        true
    }

    /// The earliest deadline, which is when the timer next needs to fire.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.list.head().map(|id| self.deadlines[id.index()])
    }

    /// Removes and returns one timeout due at `now`, if there is one.
    pub fn pop_expired(&mut self, now: Instant) -> Option<TimeoutId> {
        let head = self.list.head()?;
        if self.deadlines[head.index()] > now {
            return None;
        }
        self.list.remove(&mut self.links, head);
        Some(TimeoutId(head.0))
    }
}

impl<const N: usize> Default for TimeoutQueue<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    fn id(i: u16) -> TimeoutId {
        TimeoutId(i)
    }

    // verifies: HRM-TIME-003
    #[test]
    fn fires_in_deadline_order() {
        let mut q = TimeoutQueue::<4>::new();
        q.arm(id(0), 30);
        q.arm(id(1), 10);
        q.arm(id(2), 20);
        assert_eq!(q.next_deadline(), Some(10));
        assert_eq!(q.pop_expired(5), None);
        assert_eq!(q.pop_expired(25), Some(id(1)));
        assert_eq!(q.pop_expired(25), Some(id(2)));
        assert_eq!(q.pop_expired(25), None);
        assert_eq!(q.next_deadline(), Some(30));
    }

    // verifies: HRM-TIME-003
    #[test]
    fn fires_exactly_on_the_deadline() {
        let mut q = TimeoutQueue::<1>::new();
        q.arm(id(0), 10);
        assert_eq!(q.pop_expired(9), None);
        assert_eq!(q.pop_expired(10), Some(id(0)));
    }

    // verifies: HRM-TIME-003
    #[test]
    fn equal_deadlines_fire_in_arming_order() {
        let mut q = TimeoutQueue::<3>::new();
        for i in [2, 0, 1] {
            q.arm(id(i), 10);
        }
        assert_eq!(q.pop_expired(10), Some(id(2)));
        assert_eq!(q.pop_expired(10), Some(id(0)));
        assert_eq!(q.pop_expired(10), Some(id(1)));
    }

    // verifies: HRM-TIME-003
    #[test]
    fn rearming_replaces_the_deadline() {
        let mut q = TimeoutQueue::<2>::new();
        q.arm(id(0), 10);
        q.arm(id(1), 20);
        q.arm(id(0), 30);
        assert_eq!(q.pop_expired(25), Some(id(1)));
        assert_eq!(q.pop_expired(25), None);
    }

    // verifies: HRM-TIME-003
    #[test]
    fn cancel_reports_whether_it_was_pending() {
        let mut q = TimeoutQueue::<1>::new();
        assert!(!q.cancel(id(0)));
        q.arm(id(0), 10);
        assert!(q.cancel(id(0)));
        assert!(!q.is_pending(id(0)));
        assert_eq!(q.next_deadline(), None);
    }

    // verifies: HRM-TIME-003
    #[test]
    fn agrees_with_sorting() {
        const N: usize = 16;
        for seed in 0..100 {
            let mut rng = Rng::new(seed);
            let mut q = TimeoutQueue::<N>::new();
            let mut model: Vec<(Instant, u64, u16)> = Vec::new();
            let mut order = 0;
            let mut now = 0;
            for _ in 0..1000 {
                let slot = rng.below(N as u64) as u16;
                match rng.below(3) {
                    0 => {
                        let deadline = now + rng.below(100);
                        order += 1;
                        q.arm(id(slot), deadline);
                        model.retain(|e| e.2 != slot);
                        model.push((deadline, order, slot));
                    }
                    1 => {
                        q.cancel(id(slot));
                        model.retain(|e| e.2 != slot);
                    }
                    _ => {
                        now += rng.below(20);
                        model.sort();
                        loop {
                            let expected = model.first().filter(|e| e.0 <= now).copied();
                            assert_eq!(q.pop_expired(now).map(|t| t.0), expected.map(|e| e.2), "seed {seed}");
                            if expected.is_none() {
                                break;
                            }
                            model.remove(0);
                        }
                    }
                }
                model.sort();
                assert_eq!(q.next_deadline(), model.first().map(|e| e.0), "seed {seed}");
            }
        }
    }
}
