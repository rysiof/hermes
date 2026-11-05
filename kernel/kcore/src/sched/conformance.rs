//! The contract every scheduler must meet, plus randomized comparison of each one
//! against a deliberately naive reference model.

use super::*;
use crate::testutil::Rng;
use crate::{Instant, ThreadId, ThreadParams};
use std::vec::Vec;

const N: usize = 8;

fn t(i: u16) -> ThreadId {
    ThreadId(i)
}

fn p(priority: u8) -> ThreadParams {
    ThreadParams::priority(priority)
}

/// Properties that hold whatever ordering a scheduler claims.
fn contract<S: Scheduler>(mut new: impl FnMut() -> S) {
    // Empty schedulers have nothing to run.
    assert_eq!(new().peek(), None);

    // A lone thread is always chosen, and removal empties the scheduler.
    let mut s = new();
    s.insert(t(3), p(2));
    assert_eq!(s.peek(), Some(t(3)));
    s.remove(t(3));
    assert_eq!(s.peek(), None);

    // Reinsertion after removal works.
    s.insert(t(3), p(2));
    assert_eq!(s.peek(), Some(t(3)));

    // Equal threads are served first come, first served.
    let mut s = new();
    for i in [5, 1, 7] {
        s.insert(t(i), p(4));
    }
    assert_eq!(s.peek(), Some(t(5)));
    s.remove(t(5));
    assert_eq!(s.peek(), Some(t(1)));
    s.remove(t(1));
    assert_eq!(s.peek(), Some(t(7)));

    // Looking past threads goes in the same order, and finds nothing if nothing will do.
    let mut s = new();
    for i in [5, 1, 7] {
        s.insert(t(i), p(4));
    }
    assert_eq!(s.first_where(|_| true), Some(t(5)));
    assert_eq!(s.first_where(|id| id != t(5)), Some(t(1)));
    assert_eq!(s.first_where(|id| id == t(7)), Some(t(7)));
    assert_eq!(s.first_where(|_| false), None);

    // Rotating moves a thread behind its equals.
    let mut s = new();
    for i in [0, 1, 2] {
        s.insert(t(i), p(4));
    }
    s.rotate(t(0));
    assert_eq!(s.peek(), Some(t(1)));
    s.rotate(t(1));
    assert_eq!(s.peek(), Some(t(2)));
    s.rotate(t(2));
    assert_eq!(s.peek(), Some(t(0)));

    // No thread is lost or duplicated: draining yields each exactly once.
    let mut s = new();
    for i in 0..N as u16 {
        s.insert(t(i), p((i % 3) as u8));
    }
    let mut seen = Vec::new();
    while let Some(id) = s.peek() {
        assert!(!seen.contains(&id), "{id:?} returned twice");
        seen.push(id);
        s.remove(id);
    }
    assert_eq!(seen.len(), N);
}

// verifies: HRM-SCHED-009
#[test]
fn fifo_meets_the_contract() {
    contract(Fifo::<N>::new);
}

// verifies: HRM-SCHED-009
#[test]
fn bitmap_meets_the_contract() {
    contract(|| Bitmap::<N, 8>::new(0));
}

// verifies: HRM-SCHED-009
#[test]
fn edf_meets_the_contract() {
    contract(Edf::<N>::new);
}

// verifies: HRM-SCHED-002
#[test]
fn fifo_ignores_priority() {
    let mut s = Fifo::<N>::new();
    s.insert(t(0), p(5));
    s.insert(t(1), p(0));
    assert_eq!(s.peek(), Some(t(0)));
}

// verifies: HRM-SCHED-001
#[test]
fn bitmap_prefers_lower_priority_value() {
    let mut s = Bitmap::<N, 8>::new(0);
    s.insert(t(0), p(5));
    assert_eq!(s.peek(), Some(t(0)));
    s.insert(t(1), p(2));
    assert_eq!(s.peek(), Some(t(1)));
    s.remove(t(1));
    assert_eq!(s.peek(), Some(t(0)));
}

// verifies: HRM-SCHED-001
#[test]
fn bitmap_handles_the_highest_level() {
    let mut s = Bitmap::<N, 64>::new(0);
    s.insert(t(0), p(63));
    assert_eq!(s.peek(), Some(t(0)));
    s.remove(t(0));
    assert_eq!(s.peek(), None);
}

// verifies: HRM-SCHED-001
#[test]
fn bitmap_update_moves_between_levels() {
    let mut s = Bitmap::<N, 8>::new(0);
    s.insert(t(0), p(5));
    s.insert(t(1), p(3));
    s.update(t(0), p(1));
    assert_eq!(s.peek(), Some(t(0)));
    s.update(t(0), p(7));
    assert_eq!(s.peek(), Some(t(1)));
    s.remove(t(1));
    assert_eq!(s.peek(), Some(t(0)));
}

// verifies: HRM-SCHED-001
#[test]
#[should_panic(expected = "priority out of range")]
fn bitmap_rejects_out_of_range_priority() {
    Bitmap::<N, 8>::new(0).insert(t(0), p(8));
}

// verifies: HRM-SCHED-004
#[test]
fn bitmap_slice_expires_only_with_peers() {
    let mut s = Bitmap::<N, 8>::new(3);
    s.insert(t(0), p(1));
    s.on_switch(t(0));
    assert!(!s.on_tick(t(0), 100), "alone at its level: never expires");

    s.insert(t(1), p(1));
    s.on_switch(t(0));
    assert!(!s.on_tick(t(0), 2));
    assert!(s.on_tick(t(0), 1));

    s.rotate(t(0));
    s.on_switch(t(1));
    assert!(!s.on_tick(t(1), 2), "switching grants a fresh slice");
}

// verifies: HRM-SCHED-004
#[test]
fn bitmap_with_slicing_off_never_expires() {
    let mut s = Bitmap::<N, 8>::new(0);
    s.insert(t(0), p(1));
    s.insert(t(1), p(1));
    assert!(!s.on_tick(t(0), 1000));
}

// verifies: HRM-SCHED-005
#[test]
fn edf_orders_deadline_within_priority_only() {
    let params = |priority, deadline: Instant| ThreadParams {
        priority,
        deadline: Some(deadline),
    };
    let mut s = Edf::<N>::new();
    s.insert(t(0), params(1, 100));
    s.insert(t(1), params(1, 50));
    assert_eq!(s.peek(), Some(t(1)));

    // A higher priority wins however late its deadline.
    s.insert(t(2), params(0, 1000));
    assert_eq!(s.peek(), Some(t(2)));

    // No deadline sorts after any deadline at the same priority.
    s.remove(t(2));
    s.insert(t(3), ThreadParams::priority(1));
    s.remove(t(1));
    s.remove(t(0));
    s.insert(t(4), params(1, Instant::MAX - 1));
    assert_eq!(s.peek(), Some(t(4)));
}

// verifies: HRM-SCHED-005
#[test]
fn edf_update_reorders_in_both_directions() {
    let params = |deadline: Instant| ThreadParams {
        priority: 1,
        deadline: Some(deadline),
    };
    let mut s = Edf::<N>::new();
    for i in 0..N as u16 {
        s.insert(t(i), params(100 + i as u64));
    }
    s.update(t(7), params(1));
    assert_eq!(s.peek(), Some(t(7)));
    s.update(t(7), params(1000));
    assert_eq!(s.peek(), Some(t(0)));
}

/// A correct but naive scheduler: a vector scanned on each query.
#[derive(Default)]
struct Model {
    entries: Vec<(ThreadId, (u8, Instant, u64))>,
    arrival: u64,
    use_priority: bool,
    use_deadline: bool,
}

impl Model {
    fn key(&mut self, params: ThreadParams) -> (u8, Instant, u64) {
        self.arrival += 1;
        (
            if self.use_priority { params.priority } else { 0 },
            if self.use_deadline {
                params.deadline.unwrap_or(Instant::MAX)
            } else {
                0
            },
            self.arrival,
        )
    }

    fn insert(&mut self, id: ThreadId, params: ThreadParams) {
        let key = self.key(params);
        self.entries.push((id, key));
    }

    fn remove(&mut self, id: ThreadId) {
        self.entries.retain(|(e, _)| *e != id);
    }

    fn peek(&self) -> Option<ThreadId> {
        self.entries.iter().min_by_key(|(_, k)| *k).map(|(e, _)| *e)
    }

    fn rotate(&mut self, id: ThreadId) {
        self.arrival += 1;
        let arrival = self.arrival;
        self.entries.iter_mut().find(|(e, _)| *e == id).unwrap().1.2 = arrival;
    }

    fn update(&mut self, id: ThreadId, params: ThreadParams) {
        let key = self.key(params);
        self.entries.iter_mut().find(|(e, _)| *e == id).unwrap().1 = key;
    }

    fn runnable(&self) -> Vec<ThreadId> {
        self.entries.iter().map(|(e, _)| *e).collect()
    }
}

/// Drives a scheduler and the model with the same random operations, comparing
/// their choice after every step. Failures name the seed, so they replay exactly.
fn agrees_with_model<S: Scheduler>(mut new: impl FnMut() -> S, use_priority: bool, use_deadline: bool) {
    for seed in 0..200 {
        let mut rng = Rng::new(seed);
        let mut s = new();
        let mut model = Model {
            use_priority,
            use_deadline,
            ..Default::default()
        };
        for step in 0..500 {
            let runnable = model.runnable();
            let id = t(rng.below(N as u64) as u16);
            let params = ThreadParams {
                priority: rng.below(8) as u8,
                deadline: (use_deadline && rng.below(4) != 0).then(|| rng.below(50)),
            };
            let queued = runnable.contains(&id);
            match rng.below(4) {
                0 if !queued => {
                    s.insert(id, params);
                    model.insert(id, params);
                }
                1 if queued => {
                    s.remove(id);
                    model.remove(id);
                }
                2 if queued => {
                    s.rotate(id);
                    model.rotate(id);
                }
                3 if queued && (use_priority || use_deadline) => {
                    s.update(id, params);
                    model.update(id, params);
                }
                _ => {}
            }
            assert_eq!(s.peek(), model.peek(), "seed {seed} step {step}");
        }
    }
}

// verifies: HRM-SCHED-009
#[test]
fn fifo_agrees_with_model() {
    agrees_with_model(Fifo::<N>::new, false, false);
}

// verifies: HRM-SCHED-009
#[test]
fn bitmap_agrees_with_model() {
    agrees_with_model(|| Bitmap::<N, 8>::new(0), true, false);
}

// verifies: HRM-SCHED-009
#[test]
fn edf_agrees_with_model() {
    agrees_with_model(Edf::<N>::new, true, true);
}
