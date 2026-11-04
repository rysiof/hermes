//! Priority inheritance through chains of locks.
//!
//! A thread runs at its own priority or that of the most urgent thread waiting on a lock it holds,
//! whichever is more urgent. That thread's own priority may be inherited, so a change has to be
//! carried on: if the holder is itself blocked on a lock, that lock's holder is next.
//!
//! This recomputes rather than adjusting by a difference, so the same walk handles a waiter
//! arriving, a waiter giving up, and a lock being released, with several locks held at once.

use crate::{Priority, ThreadId};

/// What the walk needs to see of the kernel's threads and locks. Taking `&mut self` is so that an
/// implementation can open kernel cells with its token as it goes.
pub trait LockGraph {
    type Lock: Copy;

    fn base_priority(&mut self, thread: ThreadId) -> Priority;
    fn effective_priority(&mut self, thread: ThreadId) -> Priority;
    /// Must also keep the thread's place right, in the run queue or whatever it's waiting on,
    /// since a priority-ordered wait list is what the next walk looks at.
    fn set_effective_priority(&mut self, thread: ThreadId, priority: Priority);
    fn first_held(&mut self, thread: ThreadId) -> Option<Self::Lock>;
    fn next_held(&mut self, lock: Self::Lock) -> Option<Self::Lock>;
    /// The effective priority of the lock's most urgent waiter.
    fn top_waiter(&mut self, lock: Self::Lock) -> Option<Priority>;
    fn blocked_on(&mut self, thread: ThreadId) -> Option<Self::Lock>;
    fn owner(&mut self, lock: Self::Lock) -> Option<ThreadId>;
}

/// The priority a thread should be running at, given what's waiting on it right now.
pub fn wanted_priority<G: LockGraph>(graph: &mut G, thread: ThreadId) -> Priority {
    let mut wanted = graph.base_priority(thread);
    let mut held = graph.first_held(thread);
    while let Some(lock) = held {
        if let Some(waiter) = graph.top_waiter(lock) {
            wanted = wanted.min(waiter);
        }
        held = graph.next_held(lock);
    }
    wanted
}

/// Something changed about the locks `start` holds. Brings it, and everyone whose priority
/// depends on it, up to date.
///
/// This ends even if threads are deadlocked in a cycle, as it stops at the first thread whose
/// priority doesn't change, and going around a cycle priorities can only head for the most urgent
/// among them. Every step changes one thread's priority, so on the way there it's bounded by
/// threads times priorities, and in the usual case of a chain, by its length.
pub fn propagate<G: LockGraph>(graph: &mut G, start: ThreadId) {
    let mut thread = start;
    loop {
        let wanted = wanted_priority(graph, thread);
        if wanted == graph.effective_priority(thread) {
            return;
        }
        graph.set_effective_priority(thread, wanted);
        let Some(next) = graph.blocked_on(thread).and_then(|lock| graph.owner(lock)) else {
            return;
        };
        thread = next;
    }
}

/// Whether `me` blocking on `lock` would close a cycle: the lock's owner, or whoever that one is waiting
/// for in turn, is waiting for something `me` holds. Only locks are seen, so a cycle that goes through a
/// semaphore or a queue isn't.
///
/// With this asked before every wait there's never a cycle to go round, but a chain can't be longer than
/// `limit` either way, so that's as far as it looks.
pub fn would_deadlock<G: LockGraph>(graph: &mut G, me: ThreadId, lock: G::Lock, limit: usize) -> bool {
    let mut lock = lock;
    for _ in 0..limit {
        let Some(owner) = graph.owner(lock) else {
            return false;
        };
        if owner == me {
            return true;
        }
        let Some(next) = graph.blocked_on(owner) else {
            return false;
        };
        lock = next;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    /// Threads and locks in the plainest possible form.
    struct World {
        base: Vec<Priority>,
        effective: Vec<Priority>,
        held: Vec<Vec<usize>>,
        blocked: Vec<Option<usize>>,
        owner: Vec<Option<usize>>,
        waiters: Vec<Vec<usize>>,
        writes: usize,
    }

    impl World {
        fn new(base: &[Priority], locks: usize) -> Self {
            Self {
                base: base.to_vec(),
                effective: base.to_vec(),
                held: vec![Vec::new(); base.len()],
                blocked: vec![None; base.len()],
                owner: vec![None; locks],
                waiters: vec![Vec::new(); locks],
                writes: 0,
            }
        }

        fn take(&mut self, thread: usize, lock: usize) {
            assert!(self.owner[lock].is_none());
            self.owner[lock] = Some(thread);
            self.held[thread].push(lock);
        }

        fn block(&mut self, thread: usize, lock: usize) {
            self.blocked[thread] = Some(lock);
            self.waiters[lock].push(thread);
            let owner = self.owner[lock].unwrap();
            propagate(self, ThreadId(owner as u16));
        }

        fn give_up(&mut self, thread: usize) {
            let lock = self.blocked[thread].take().unwrap();
            self.waiters[lock].retain(|t| *t != thread);
            let owner = self.owner[lock].unwrap();
            propagate(self, ThreadId(owner as u16));
        }

        /// As the kernel's unlock does: the most urgent waiter gets the lock.
        fn release(&mut self, thread: usize, lock: usize) {
            self.held[thread].retain(|l| *l != lock);
            self.owner[lock] = None;
            let next = (0..self.waiters[lock].len())
                .min_by_key(|i| self.effective[self.waiters[lock][*i]])
                .map(|i| self.waiters[lock].remove(i));
            if let Some(next) = next {
                self.blocked[next] = None;
                self.owner[lock] = Some(next);
                self.held[next].push(lock);
                propagate(self, ThreadId(next as u16));
            }
            propagate(self, ThreadId(thread as u16));
        }

        /// Would this thread blocking on this lock close a cycle?
        fn would_deadlock(&self, thread: usize, lock: usize) -> bool {
            let mut at = lock;
            for _ in 0..self.base.len() + 1 {
                let Some(owner) = self.owner[at] else {
                    return false;
                };
                if owner == thread {
                    return true;
                }
                match self.blocked[owner] {
                    Some(next) => at = next,
                    None => return false,
                }
            }
            true
        }

        /// What everyone's priority should be, by working it out from nothing every time.
        fn model(&self) -> Vec<Priority> {
            let mut priorities = self.base.clone();
            for _ in 0..=self.base.len() {
                for thread in 0..self.base.len() {
                    for lock in &self.held[thread] {
                        for waiter in &self.waiters[*lock] {
                            priorities[thread] = priorities[thread].min(priorities[*waiter]);
                        }
                    }
                }
            }
            priorities
        }
    }

    impl LockGraph for World {
        type Lock = usize;

        fn base_priority(&mut self, thread: ThreadId) -> Priority {
            self.base[thread.index()]
        }
        fn effective_priority(&mut self, thread: ThreadId) -> Priority {
            self.effective[thread.index()]
        }
        fn set_effective_priority(&mut self, thread: ThreadId, priority: Priority) {
            self.writes += 1;
            self.effective[thread.index()] = priority;
        }
        fn first_held(&mut self, thread: ThreadId) -> Option<usize> {
            self.held[thread.index()].first().copied()
        }
        fn next_held(&mut self, lock: usize) -> Option<usize> {
            let held = &self.held[self.owner[lock]?];
            let at = held.iter().position(|l| *l == lock)?;
            held.get(at + 1).copied()
        }
        fn top_waiter(&mut self, lock: usize) -> Option<Priority> {
            self.waiters[lock].iter().map(|t| self.effective[*t]).min()
        }
        fn blocked_on(&mut self, thread: ThreadId) -> Option<usize> {
            self.blocked[thread.index()]
        }
        fn owner(&mut self, lock: usize) -> Option<ThreadId> {
            self.owner[lock].map(|t| ThreadId(t as u16))
        }
    }

    // verifies: HRM-MUTEX-004
    #[test]
    fn inherits_through_a_chain() {
        // 0 holds lock 0. 1 holds lock 1 and waits on lock 0. 2 waits on lock 1.
        let mut world = World::new(&[30, 20, 10], 2);
        world.take(0, 0);
        world.take(1, 1);
        world.block(1, 0);
        assert_eq!(world.effective, [20, 20, 10]);
        world.block(2, 1);
        assert_eq!(world.effective, [10, 10, 10]);
    }

    // verifies: HRM-MUTEX-006
    #[test]
    fn falls_back_when_a_waiter_gives_up() {
        let mut world = World::new(&[30, 20, 10], 2);
        world.take(0, 0);
        world.take(1, 1);
        world.block(1, 0);
        world.block(2, 1);
        world.give_up(2);
        assert_eq!(world.effective, [20, 20, 10]);
    }

    // verifies: HRM-MUTEX-005
    #[test]
    fn a_release_keeps_what_other_locks_still_require() {
        let mut world = World::new(&[30, 20, 10], 2);
        world.take(0, 0);
        world.take(0, 1);
        world.block(2, 0);
        world.block(1, 1);
        assert_eq!(world.effective[0], 10);
        world.release(0, 0);
        assert_eq!(world.effective[0], 20, "the other lock still has a waiter of 20");
        world.release(0, 1);
        assert_eq!(world.effective[0], 30);
    }

    // verifies: HRM-MUTEX-003
    #[test]
    fn a_lock_goes_to_its_most_urgent_waiter_who_inherits_from_the_rest() {
        // Thread 2 is only urgent by inheritance, from thread 3 waiting on a lock it holds, and
        // it's that which puts it ahead of thread 1.
        let mut world = World::new(&[30, 25, 28, 10], 2);
        world.take(0, 0);
        world.take(2, 1);
        world.block(1, 0);
        world.block(2, 0);
        world.block(3, 1);
        assert_eq!(world.effective, [10, 25, 10, 10]);
        world.release(0, 0);
        assert_eq!(world.owner[0], Some(2));
        assert_eq!(world.effective, [30, 25, 10, 10]);
        world.release(2, 1);
        assert_eq!(world.owner[1], Some(3));
        assert_eq!(world.effective, [30, 25, 25, 10], "now it inherits only from thread 1");
    }

    // verifies: HRM-MUTEX-008
    #[test]
    fn a_deadlock_cycle_does_not_hang_the_walk() {
        let mut world = World::new(&[30, 20], 2);
        world.take(0, 0);
        world.take(1, 1);
        world.block(0, 1);
        world.block(1, 0);
        assert_eq!(world.effective, [20, 20]);
        assert!(world.writes < 8, "wrote {} priorities", world.writes);
    }

    // verifies: HRM-MUTEX-003
    #[test]
    fn matches_working_it_out_from_nothing_under_random_operations() {
        const THREADS: usize = 8;
        const LOCKS: usize = 6;
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let base: Vec<Priority> = (0..THREADS).map(|_| rng.below(32) as Priority).collect();
            let mut world = World::new(&base, LOCKS);
            for _ in 0..1000 {
                let thread = rng.below(THREADS as u64) as usize;
                let lock = rng.below(LOCKS as u64) as usize;
                match rng.below(3) {
                    0 if world.blocked[thread].is_none() => match world.owner[lock] {
                        None => world.take(thread, lock),
                        Some(owner) if owner != thread && !world.would_deadlock(thread, lock) => {
                            world.block(thread, lock);
                        }
                        _ => {}
                    },
                    1 if world.blocked[thread].is_some() => world.give_up(thread),
                    2 if world.blocked[thread].is_none() && !world.held[thread].is_empty() => {
                        let at = rng.below(world.held[thread].len() as u64) as usize;
                        let lock = world.held[thread][at];
                        world.release(thread, lock);
                    }
                    _ => {}
                }
                assert_eq!(world.effective, world.model(), "seed {seed}");
            }
        }
    }

    // verifies: HRM-MUTEX-008
    #[test]
    fn a_cycle_is_seen_however_long_it_is() {
        // 0 holds lock 0 and waits for 1, held by 1, which waits for 2, held by 2.
        let mut world = World::new(&[5, 5, 5], 3);
        world.take(0, 0);
        world.take(1, 1);
        world.take(2, 2);
        world.block(0, 1);
        world.block(1, 2);
        assert!(
            would_deadlock(&mut world, ThreadId(2), 0, 3),
            "2 wanting 0 closes the loop"
        );
        assert!(would_deadlock(&mut world, ThreadId(2), 1, 3));
    }

    // verifies: HRM-MUTEX-008
    #[test]
    fn a_chain_that_does_not_come_back_is_not_a_deadlock() {
        let mut world = World::new(&[5, 5, 5], 3);
        world.take(1, 1);
        world.take(2, 2);
        world.block(1, 2);
        assert!(
            !would_deadlock(&mut world, ThreadId(0), 1, 3),
            "0 only waits behind them"
        );
        assert!(!would_deadlock(&mut world, ThreadId(0), 0, 3), "nobody has lock 0");
    }
}
