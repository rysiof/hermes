//! Fixed-priority preemptive scheduling in O(1): a bitmap of non-empty levels over
//! a FIFO per level, with optional time slicing among equals.

use super::Scheduler;
use crate::list::{IdList, Links};
use crate::{Priority, ThreadId, ThreadParams};

/// `L` is the number of priority levels, at most 64.
pub struct Bitmap<const N: usize, const L: usize> {
    links: Links<N>,
    levels: [IdList; L],
    level_of: [Priority; N],
    occupied: u64,
    slice_ticks: u32,
    slice_left: u32,
}

impl<const N: usize, const L: usize> Bitmap<N, L> {
    const LEVELS_FIT: () = assert!(L >= 1 && L <= 64, "Bitmap supports 1 to 64 priority levels");

    /// `slice_ticks` of 0 turns time slicing off.
    pub const fn new(slice_ticks: u32) -> Self {
        let () = Self::LEVELS_FIT;
        Self {
            links: Links::new(),
            levels: [IdList::new(); L],
            level_of: [0; N],
            occupied: 0,
            slice_ticks,
            slice_left: slice_ticks,
        }
    }

    /// The slice for whichever thread goes on the CPU next. Takes effect at its `on_switch`.
    pub fn set_next_slice(&mut self, ticks: u32) {
        self.slice_ticks = ticks;
    }

    /// The slice the running thread was given, 0 if it has none.
    pub const fn running_slice(&self) -> u32 {
        self.slice_ticks
    }

    fn level(priority: Priority) -> usize {
        assert!((priority as usize) < L, "priority out of range");
        priority as usize
    }

    fn unlink(&mut self, id: ThreadId) {
        let level = self.level_of[id.index()] as usize;
        self.levels[level].remove(&mut self.links, id);
        if self.levels[level].is_empty() {
            self.occupied &= !(1 << level);
        }
    }

    fn link(&mut self, id: ThreadId, level: usize) {
        self.levels[level].push_back(&mut self.links, id);
        self.level_of[id.index()] = level as Priority;
        self.occupied |= 1 << level;
    }
}

impl<const N: usize, const L: usize> Scheduler for Bitmap<N, L> {
    const PREEMPTIVE: bool = true;

    fn insert(&mut self, id: ThreadId, params: ThreadParams) {
        self.link(id, Self::level(params.priority));
    }

    fn remove(&mut self, id: ThreadId) {
        self.unlink(id);
    }

    fn peek(&self) -> Option<ThreadId> {
        if self.occupied == 0 {
            return None;
        }
        self.levels[self.occupied.trailing_zeros() as usize].head()
    }

    fn rotate(&mut self, id: ThreadId) {
        let level = self.level_of[id.index()] as usize;
        self.unlink(id);
        self.link(id, level);
    }

    fn update(&mut self, id: ThreadId, params: ThreadParams) {
        self.unlink(id);
        self.link(id, Self::level(params.priority));
    }

    fn on_tick(&mut self, current: ThreadId, elapsed: u32) -> bool {
        if self.slice_ticks == 0 {
            return false;
        }
        // A thread alone at its level keeps the CPU however long it runs.
        let level = self.level_of[current.index()] as usize;
        if self.links.next(current).is_none() && self.levels[level].head() == Some(current) {
            self.slice_left = self.slice_ticks;
            return false;
        }
        self.slice_left = self.slice_left.saturating_sub(elapsed);
        self.slice_left == 0
    }

    fn on_switch(&mut self, _current: ThreadId) {
        self.slice_left = self.slice_ticks;
    }

    fn first_where(&self, mut eligible: impl FnMut(ThreadId) -> bool) -> Option<ThreadId> {
        let mut occupied = self.occupied;
        while occupied != 0 {
            let level = occupied.trailing_zeros() as usize;
            occupied &= occupied - 1;
            let mut at = self.levels[level].head();
            while let Some(id) = at {
                if eligible(id) {
                    return Some(id);
                }
                at = self.links.next(id);
            }
        }
        None
    }

    fn outranks(thread: ThreadParams, other: ThreadParams) -> bool {
        thread.priority < other.priority
    }

    fn slice_ticks(&self) -> u32 {
        self.slice_ticks
    }

    fn has_peers(&self, id: ThreadId) -> bool {
        let level = self.level_of[id.index()] as usize;
        self.links.next(id).is_some() || self.levels[level].head() != Some(id)
    }
}
