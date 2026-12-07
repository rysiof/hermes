//! Who is polling what. A thread polling has no wait list to be on, since it's waiting for any of
//! several things, and every thread is on one list at most: that's what bounds the links. So it's on
//! none, like a sleeping thread, and what it's waiting for is written down here instead. Whoever is
//! waiting is a `W`: a thread, or a triggered work item (`k_work_poll`), which no thread waits for.
//!
//! An object says what happened by its address, and the bits it now holds if it has any, and this
//! finds whoever that's enough for. It takes all of a thread's registrations off at once when it
//! does, as what a woken thread needs is to look for itself, once.

use crate::ThreadId;
use crate::sync::event::{Mode, Wanted};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Registration<W> {
    key: usize,
    thread: W,
    mask: u32,
    mode: Mode,
}

/// There isn't room for everything a thread wants to wait for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TableFull;

/// What's being polled, for `N` registrations in all, by waiters of type `W`.
#[derive(Clone, Copy, Debug)]
pub struct PollTable<const N: usize, W = ThreadId> {
    slots: [Option<Registration<W>>; N],
    used: usize,
}

impl<const N: usize, W: Copy + Eq> PollTable<N, W> {
    pub const fn new() -> Self {
        Self {
            slots: [None; N],
            used: 0,
        }
    }

    /// How many registrations are in use.
    pub const fn used(&self) -> usize {
        self.used
    }

    /// Adds everything a thread is about to wait for, or nothing if it doesn't all fit. Each is an
    /// object's address and what it takes: a mask and how much of it.
    pub fn register(
        &mut self,
        thread: W,
        wanted: impl ExactSizeIterator<Item = (usize, u32, Mode)>,
    ) -> Result<(), TableFull> {
        if wanted.len() > N - self.used {
            return Err(TableFull);
        }
        let mut free = 0;
        for (key, mask, mode) in wanted {
            while self.slots[free].is_some() {
                free += 1;
            }
            self.slots[free] = Some(Registration {
                key,
                thread,
                mask,
                mode,
            });
            self.used += 1;
        }
        Ok(())
    }

    /// Puts what a waiter waits for in place of what it waited for, all or nothing: with no room, what it
    /// had stays.
    pub fn replace(
        &mut self,
        thread: W,
        wanted: impl ExactSizeIterator<Item = (usize, u32, Mode)>,
    ) -> Result<(), TableFull> {
        let had = self.slots.iter().flatten().filter(|r| r.thread == thread).count();
        if wanted.len() > N - self.used + had {
            return Err(TableFull);
        }
        self.remove_thread(thread);
        self.register(thread, wanted)
    }

    /// Takes off all of a thread's registrations, and says if there were any.
    pub fn remove_thread(&mut self, thread: W) -> bool {
        let mut any = false;
        for slot in &mut self.slots {
            if slot.is_some_and(|r| r.thread == thread) {
                *slot = None;
                self.used -= 1;
                any = true;
            }
        }
        any
    }

    /// Finds a thread waiting on `key` for what `bits` holds, and takes off all it was waiting for.
    /// Call until there are no more, as everyone who's waiting gets to look.
    pub fn take_satisfied(&mut self, key: usize, bits: u32) -> Option<W> {
        if self.used == 0 {
            return None;
        }
        let thread = self.slots.iter().flatten().find_map(|r| {
            let wanted = Wanted {
                mask: r.mask,
                mode: r.mode,
                consume: false,
            };
            (r.key == key && wanted.matched_by(bits).is_some()).then_some(r.thread)
        })?;
        self.remove_thread(thread);
        Some(thread)
    }
}

impl<const N: usize, W: Copy + Eq> Default for PollTable<N, W> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    fn any(key: usize) -> (usize, u32, Mode) {
        (key, 1, Mode::Any)
    }

    #[test]
    fn a_thread_is_found_by_any_of_its_objects_and_leaves_all_of_them() {
        let mut table = PollTable::<4>::new();
        let thread = ThreadId(1);
        table.register(thread, [any(10), any(20)].into_iter()).unwrap();
        assert_eq!(table.used(), 2);
        assert_eq!(table.take_satisfied(30, 1), None);
        assert_eq!(table.take_satisfied(20, 1), Some(thread));
        assert_eq!(table.used(), 0);
        assert_eq!(table.take_satisfied(10, 1), None);
    }

    #[test]
    fn everyone_waiting_on_an_object_is_found() {
        let mut table = PollTable::<4>::new();
        table.register(ThreadId(1), [any(10)].into_iter()).unwrap();
        table.register(ThreadId(2), [any(10), any(11)].into_iter()).unwrap();
        let mut found = Vec::new();
        while let Some(thread) = table.take_satisfied(10, 1) {
            found.push(thread.0);
        }
        found.sort();
        assert_eq!(found, [1, 2]);
        assert_eq!(table.used(), 0);
    }

    #[test]
    fn bits_have_to_be_enough_for_what_was_asked() {
        let mut table = PollTable::<4>::new();
        table
            .register(ThreadId(1), [(10, 0b110, Mode::All)].into_iter())
            .unwrap();
        table
            .register(ThreadId(2), [(10, 0b001, Mode::Any)].into_iter())
            .unwrap();
        assert_eq!(table.take_satisfied(10, 0b010), None);
        assert_eq!(table.take_satisfied(10, 0b1000), None);
        assert_eq!(table.take_satisfied(10, 0b111), Some(ThreadId(1)));
        assert_eq!(table.take_satisfied(10, 0b111), Some(ThreadId(2)));
    }

    #[test]
    fn registering_is_all_or_nothing() {
        let mut table = PollTable::<3>::new();
        table.register(ThreadId(1), [any(1), any(2)].into_iter()).unwrap();
        assert_eq!(
            table.register(ThreadId(2), [any(3), any(4)].into_iter()),
            Err(TableFull)
        );
        assert_eq!(table.used(), 2);
        assert_eq!(table.take_satisfied(3, 1), None);
        table.register(ThreadId(2), [any(3)].into_iter()).unwrap();
        assert!(table.remove_thread(ThreadId(1)));
        assert!(!table.remove_thread(ThreadId(1)));
        assert_eq!(table.used(), 1);
        // Spaces left by those that went get used.
        table.register(ThreadId(3), [any(5), any(6)].into_iter()).unwrap();
        assert_eq!(table.used(), 3);
    }

    #[test]
    fn replacing_is_all_or_nothing_and_counts_what_it_gives_back() {
        let mut table = PollTable::<4>::new();
        table.register(ThreadId(1), [any(1), any(2)].into_iter()).unwrap();
        table.register(ThreadId(2), [any(3)].into_iter()).unwrap();
        // Three fit, given back the two it had.
        table
            .replace(ThreadId(1), [any(4), any(5), any(6)].into_iter())
            .unwrap();
        assert_eq!(table.used(), 4);
        assert_eq!(table.take_satisfied(1, 1), None);
        // Four don't: and what it had is still there.
        assert_eq!(
            table.replace(ThreadId(1), [any(7), any(8), any(9), any(10)].into_iter()),
            Err(TableFull)
        );
        assert_eq!(table.used(), 4);
        assert_eq!(table.take_satisfied(5, 1), Some(ThreadId(1)));
    }

    #[test]
    fn matches_a_vec_under_random_operations() {
        for seed in 0..50 {
            let mut rng = Rng::new(seed);
            let mut table = PollTable::<8>::new();
            let mut model: Vec<(usize, u16, u32, bool)> = Vec::new();
            for _ in 0..3000 {
                match rng.below(3) {
                    0 => {
                        let thread = rng.below(5) as u16;
                        let count = 1 + rng.below(3) as usize;
                        let wanted: Vec<_> = (0..count)
                            .map(|_| (rng.below(4) as usize, rng.below(8) as u32, rng.below(2) == 0))
                            .collect();
                        let result = table.register(
                            ThreadId(thread),
                            wanted
                                .iter()
                                .map(|w| (w.0, w.1, if w.2 { Mode::All } else { Mode::Any })),
                        );
                        if model.len() + count <= 8 {
                            assert_eq!(result, Ok(()));
                            model.extend(wanted.iter().map(|w| (w.0, thread, w.1, w.2)));
                        } else {
                            assert_eq!(result, Err(TableFull));
                        }
                    }
                    1 => {
                        let thread = rng.below(5) as u16;
                        let had = model.iter().any(|m| m.1 == thread);
                        assert_eq!(table.remove_thread(ThreadId(thread)), had);
                        model.retain(|m| m.1 != thread);
                    }
                    _ => {
                        let key = rng.below(4) as usize;
                        let bits = rng.below(8) as u32;
                        let satisfied = |m: &&(usize, u16, u32, bool)| {
                            m.0 == key
                                && if m.3 {
                                    bits & m.2 == m.2 && m.2 != 0
                                } else {
                                    bits & m.2 != 0
                                }
                        };
                        let mut wanted: Vec<u16> = model.iter().filter(satisfied).map(|m| m.1).collect();
                        wanted.sort();
                        wanted.dedup();
                        let mut found = Vec::new();
                        while let Some(thread) = table.take_satisfied(key, bits) {
                            found.push(thread.0);
                        }
                        found.sort();
                        assert_eq!(found, wanted);
                        model.retain(|m| !wanted.contains(&m.1));
                    }
                }
                assert_eq!(table.used(), model.len());
            }
        }
    }
}
