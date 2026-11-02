//! Earliest-deadline-first scheduling within each priority, on an indexed binary
//! heap. Threads with no deadline sort after any deadline at their priority.

use super::Scheduler;
use crate::{Instant, Priority, ThreadId, ThreadParams};

/// Heap order: priority, then deadline, then arrival. Arrival makes equals FIFO.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    priority: Priority,
    deadline: Instant,
    arrival: u64,
}

const NOT_QUEUED: u16 = u16::MAX;

pub struct Edf<const N: usize> {
    heap: [ThreadId; N],
    len: usize,
    position: [u16; N],
    keys: [Key; N],
    next_arrival: u64,
}

impl<const N: usize> Edf<N> {
    pub const fn new() -> Self {
        Self {
            heap: [ThreadId(0); N],
            len: 0,
            position: [NOT_QUEUED; N],
            keys: [Key {
                priority: 0,
                deadline: 0,
                arrival: 0,
            }; N],
            next_arrival: 0,
        }
    }

    fn key_for(&mut self, params: ThreadParams) -> Key {
        let arrival = self.next_arrival;
        self.next_arrival += 1;
        Key {
            priority: params.priority,
            deadline: params.deadline.unwrap_or(Instant::MAX),
            arrival,
        }
    }

    fn key_at(&self, slot: usize) -> Key {
        self.keys[self.heap[slot].index()]
    }

    fn place(&mut self, slot: usize, id: ThreadId) {
        self.heap[slot] = id;
        self.position[id.index()] = slot as u16;
    }

    fn sift_up(&mut self, mut slot: usize) {
        let id = self.heap[slot];
        let key = self.keys[id.index()];
        while slot > 0 {
            let parent = (slot - 1) / 2;
            if self.key_at(parent) <= key {
                break;
            }
            self.place(slot, self.heap[parent]);
            slot = parent;
        }
        self.place(slot, id);
    }

    fn sift_down(&mut self, mut slot: usize) {
        let id = self.heap[slot];
        let key = self.keys[id.index()];
        loop {
            let left = 2 * slot + 1;
            if left >= self.len {
                break;
            }
            let right = left + 1;
            let child = if right < self.len && self.key_at(right) < self.key_at(left) {
                right
            } else {
                left
            };
            if key <= self.key_at(child) {
                break;
            }
            self.place(slot, self.heap[child]);
            slot = child;
        }
        self.place(slot, id);
    }

    fn slot_of(&self, id: ThreadId) -> usize {
        let slot = self.position[id.index()];
        assert!(slot != NOT_QUEUED, "thread is not runnable");
        slot as usize
    }

    /// Restores heap order after the key at `slot` changed.
    fn fix(&mut self, slot: usize) {
        self.sift_up(slot);
        // If the key moved up, `slot` now holds its old parent, which is already
        // in order with everything below, so this does nothing.
        self.sift_down(slot);
    }
}

impl<const N: usize> Default for Edf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Scheduler for Edf<N> {
    const PREEMPTIVE: bool = true;

    fn insert(&mut self, id: ThreadId, params: ThreadParams) {
        assert!(self.position[id.index()] == NOT_QUEUED, "thread is already runnable");
        self.keys[id.index()] = self.key_for(params);
        let slot = self.len;
        self.len += 1;
        self.place(slot, id);
        self.sift_up(slot);
    }

    fn remove(&mut self, id: ThreadId) {
        let slot = self.slot_of(id);
        self.position[id.index()] = NOT_QUEUED;
        self.len -= 1;
        if slot != self.len {
            let moved = self.heap[self.len];
            self.place(slot, moved);
            self.fix(slot);
        }
    }

    fn peek(&self) -> Option<ThreadId> {
        (self.len > 0).then(|| self.heap[0])
    }

    fn rotate(&mut self, id: ThreadId) {
        let slot = self.slot_of(id);
        self.keys[id.index()].arrival = self.next_arrival;
        self.next_arrival += 1;
        self.fix(slot);
    }

    fn update(&mut self, id: ThreadId, params: ThreadParams) {
        let slot = self.slot_of(id);
        self.keys[id.index()] = self.key_for(params);
        self.fix(slot);
    }

    fn on_tick(&mut self, _current: ThreadId, _elapsed: u32) -> bool {
        false
    }

    fn on_switch(&mut self, _current: ThreadId) {}

    /// O(n): a heap's only in order at the top, and what's wanted may be anywhere in it.
    fn first_where(&self, mut eligible: impl FnMut(ThreadId) -> bool) -> Option<ThreadId> {
        let mut best: Option<ThreadId> = None;
        for &id in &self.heap[..self.len] {
            let better = best.is_none_or(|other| self.keys[id.index()] < self.keys[other.index()]);
            if better && eligible(id) {
                best = Some(id);
            }
        }
        best
    }

    fn outranks(thread: ThreadParams, other: ThreadParams) -> bool {
        let key = |p: ThreadParams| (p.priority, p.deadline.unwrap_or(Instant::MAX));
        key(thread) < key(other)
    }
}
