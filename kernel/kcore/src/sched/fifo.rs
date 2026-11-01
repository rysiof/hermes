//! Cooperative run-to-block scheduling. The smallest option; ignores priorities.

use super::Scheduler;
use crate::list::{IdList, Links};
use crate::{ThreadId, ThreadParams};

pub struct Fifo<const N: usize> {
    links: Links<N>,
    queue: IdList,
}

impl<const N: usize> Fifo<N> {
    pub const fn new() -> Self {
        Self {
            links: Links::new(),
            queue: IdList::new(),
        }
    }
}

impl<const N: usize> Default for Fifo<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Scheduler for Fifo<N> {
    const PREEMPTIVE: bool = false;

    fn insert(&mut self, id: ThreadId, _params: ThreadParams) {
        self.queue.push_back(&mut self.links, id);
    }

    fn remove(&mut self, id: ThreadId) {
        self.queue.remove(&mut self.links, id);
    }

    fn peek(&self) -> Option<ThreadId> {
        self.queue.head()
    }

    fn rotate(&mut self, id: ThreadId) {
        self.queue.remove(&mut self.links, id);
        self.queue.push_back(&mut self.links, id);
    }

    fn update(&mut self, _id: ThreadId, _params: ThreadParams) {}

    fn on_tick(&mut self, _current: ThreadId, _elapsed: u32) -> bool {
        false
    }

    fn on_switch(&mut self, _current: ThreadId) {}

    fn first_where(&self, mut eligible: impl FnMut(ThreadId) -> bool) -> Option<ThreadId> {
        let mut at = self.queue.head();
        while let Some(id) = at {
            if eligible(id) {
                return Some(id);
            }
            at = self.links.next(id);
        }
        None
    }

    fn outranks(_thread: ThreadParams, _other: ThreadParams) -> bool {
        false
    }
}
