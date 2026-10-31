//! Which wait queue serves which futex word.
//!
//! A futex word is user memory, so the kernel can't keep anything in it, and there can be as many
//! as a domain has words. What's bounded is the number being waited on: each needs a waiter, and
//! a thread waits on one at a time. So `N` queues, one per thread, can never run out, and a queue
//! whose key no longer matches anyone is simply reused.
//!
//! A queue doesn't need to be given back. It's free when it's empty, however it became so: wakes,
//! timeouts or a waiter being killed. Those last two go through the kernel's general wait code,
//! which knows nothing of futexes, and this way they don't have to.

/// A futex word's address. Only threads the kernel has checked may write the word ever
/// use one, so the same word in memory shared by two domains is the same futex to both.
pub type Key = usize;

pub struct FutexTable<const N: usize> {
    keys: [Option<Key>; N],
    /// The word each thread has been woken from, until it gets to run again.
    woken: [Option<Key>; N],
}

impl<const N: usize> FutexTable<N> {
    pub const fn new() -> Self {
        Self {
            keys: [None; N],
            woken: [None; N],
        }
    }

    /// The queue this key's waiters are on, if it has one.
    pub fn queue_of(&self, key: Key) -> Option<usize> {
        self.keys.iter().position(|k| *k == Some(key))
    }

    /// The queue for a thread about to wait on `key`. `is_empty` says whether a queue has waiters.
    /// This returns `None` only if there are `N` queues in use, which `N` threads can't manage
    /// while one of them is here asking.
    pub fn claim(&mut self, key: Key, mut is_empty: impl FnMut(usize) -> bool) -> Option<usize> {
        // Looking for the key comes first and looks at all of them: going by the first empty queue
        // would give a key's waiters two queues, one of which a wake wouldn't reach.
        if let Some(queue) = self.queue_of(key) {
            return Some(queue);
        }
        let queue = (0..N).find(|queue| self.keys[*queue].is_none() || is_empty(*queue))?;
        self.keys[queue] = Some(key);
        Some(queue)
    }

    /// A wake chose this thread, and it's on its way out of the wait.
    pub fn note_woken(&mut self, thread: usize, key: Key) {
        self.woken[thread] = Some(key);
    }

    /// The thread is running again, so the wake reached it.
    pub fn clear_woken(&mut self, thread: usize) {
        self.woken[thread] = None;
    }

    /// The thread was killed. If a wake was on its way to it, this is the word that wake was for,
    /// and someone else waiting on it has to have it instead: a mutex's waiters take turns
    /// passing a single wake along, so one lost here leaves the rest asleep with the mutex free.
    pub fn take_woken(&mut self, thread: usize) -> Option<Key> {
        self.woken[thread].take()
    }
}

impl<const N: usize> Default for FutexTable<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::{BTreeMap, VecDeque};
    use std::vec::Vec;

    #[test]
    fn the_same_key_gets_the_same_queue() {
        let mut table = FutexTable::<3>::new();
        let queue = table.claim(0x100, |_| false).unwrap();
        assert_eq!(table.claim(0x100, |_| false), Some(queue));
        assert_ne!(table.claim(0x200, |_| false), Some(queue));
        assert_eq!(table.queue_of(0x100), Some(queue));
        assert_eq!(table.queue_of(0x300), None);
    }

    #[test]
    fn an_empty_queue_can_serve_another_key() {
        let mut table = FutexTable::<1>::new();
        let queue = table.claim(0x100, |_| true).unwrap();
        assert_eq!(table.claim(0x200, |_| true), Some(queue));
        assert_eq!(table.queue_of(0x100), None, "the old key no longer has it");
    }

    #[test]
    fn an_empty_queue_later_in_the_table_keeps_its_key() {
        let mut table = FutexTable::<2>::new();
        assert_eq!(table.claim(0x100, |_| false), Some(0));
        assert_eq!(table.claim(0x200, |_| false), Some(1));
        // The first is empty, but a waiter on the second has to join the second.
        assert_eq!(table.claim(0x200, |queue| queue == 0), Some(1));
    }

    #[test]
    fn a_full_table_has_no_queue_for_a_new_key() {
        let mut table = FutexTable::<1>::new();
        table.claim(0x100, |_| false).unwrap();
        assert_eq!(table.claim(0x200, |_| false), None);
    }

    #[test]
    fn a_killed_thread_passes_on_a_wake_only_if_one_was_coming() {
        let mut table = FutexTable::<2>::new();
        assert_eq!(table.take_woken(0), None);
        table.note_woken(0, 0x100);
        assert_eq!(table.take_woken(0), Some(0x100));
        assert_eq!(table.take_woken(0), None);
        table.note_woken(1, 0x100);
        table.clear_woken(1);
        assert_eq!(table.take_woken(1), None);
    }

    const THREADS: usize = 6;

    // Against real queues, which is how the kernel uses it: waits on a few words, wakes of any
    // number, and waiters leaving on their own. The model says who's waiting on which word.
    #[test]
    fn matches_a_map_of_waiters_under_random_operations() {
        for seed in 0..100 {
            let mut rng = Rng::new(seed);
            let mut table = FutexTable::<THREADS>::new();
            let mut queues: [VecDeque<usize>; THREADS] = Default::default();
            let mut model: BTreeMap<Key, VecDeque<usize>> = BTreeMap::new();
            let mut waiting = [false; THREADS];
            for _ in 0..2000 {
                let key = 0x1000 + rng.below(9) as usize * 4;
                let thread = rng.below(THREADS as u64) as usize;
                match rng.below(4) {
                    0 | 1 if !waiting[thread] => {
                        let queue = table
                            .claim(key, |queue| queues[queue].is_empty())
                            .expect("a thread not waiting always finds a queue");
                        queues[queue].push_back(thread);
                        model.entry(key).or_default().push_back(thread);
                        waiting[thread] = true;
                    }
                    2 => {
                        let mut left = rng.below(3);
                        while left > 0 {
                            let woken = table.queue_of(key).and_then(|q| queues[q].pop_front());
                            let expected = model.get_mut(&key).and_then(VecDeque::pop_front);
                            assert_eq!(woken, expected, "key {key:#x}");
                            let Some(woken) = woken else {
                                break;
                            };
                            waiting[woken] = false;
                            left -= 1;
                        }
                    }
                    3 if waiting[thread] => {
                        // A timeout or a kill. Nothing in the table hears about it.
                        let queue = queues.iter().position(|q| q.contains(&thread)).unwrap();
                        queues[queue].retain(|t| *t != thread);
                        for waiters in model.values_mut() {
                            waiters.retain(|t| *t != thread);
                        }
                        waiting[thread] = false;
                    }
                    _ => {}
                }
                // A word being waited on is served by exactly one queue, holding exactly them.
                for (key, waiters) in &model {
                    if waiters.is_empty() {
                        continue;
                    }
                    let holders: Vec<usize> = (0..THREADS).filter(|q| table.keys[*q] == Some(*key)).collect();
                    assert_eq!(holders.len(), 1, "key {key:#x} has several queues");
                    assert_eq!(&queues[holders[0]], waiters);
                }
            }
        }
    }
}
