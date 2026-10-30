//! Doubly linked lists of thread IDs, stored as arrays.
//!
//! A thread is on at most one list at a time, so one [`Links`] table indexed by ID
//! serves any number of [`IdList`] heads. This is what lets the kernel do without
//! intrusive pointers, and therefore without `unsafe`, for its run and wait queues.

use crate::ThreadId;

#[derive(Clone, Copy)]
struct Link {
    next: Option<ThreadId>,
    prev: Option<ThreadId>,
    linked: bool,
}

/// Link storage for up to `N` threads.
pub struct Links<const N: usize> {
    entries: [Link; N],
}

impl<const N: usize> Links<N> {
    pub const fn new() -> Self {
        Self {
            entries: [Link {
                next: None,
                prev: None,
                linked: false,
            }; N],
        }
    }

    pub const fn is_linked(&self, id: ThreadId) -> bool {
        self.entries[id.index()].linked
    }

    pub const fn next(&self, id: ThreadId) -> Option<ThreadId> {
        self.entries[id.index()].next
    }
}

impl<const N: usize> Default for Links<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// A list head. All operations take the [`Links`] table the list lives in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IdList {
    head: Option<ThreadId>,
    tail: Option<ThreadId>,
}

impl IdList {
    pub const fn new() -> Self {
        Self { head: None, tail: None }
    }

    pub const fn head(&self) -> Option<ThreadId> {
        self.head
    }

    pub const fn is_empty(&self) -> bool {
        self.head.is_none()
    }

    pub fn push_back<const N: usize>(&mut self, links: &mut Links<N>, id: ThreadId) {
        assert!(!links.is_linked(id), "thread is already on a list");
        links.entries[id.index()] = Link {
            next: None,
            prev: self.tail,
            linked: true,
        };
        match self.tail {
            Some(tail) => links.entries[tail.index()].next = Some(id),
            None => self.head = Some(id),
        }
        self.tail = Some(id);
    }

    /// Inserts `id` before the first element for which `goes_before` is true,
    /// or at the back if there is none.
    pub fn insert_ordered<const N: usize>(
        &mut self,
        links: &mut Links<N>,
        id: ThreadId,
        mut goes_before: impl FnMut(ThreadId) -> bool,
    ) {
        assert!(!links.is_linked(id), "thread is already on a list");
        let mut cursor = self.head;
        while let Some(current) = cursor {
            if goes_before(current) {
                let prev = links.entries[current.index()].prev;
                links.entries[id.index()] = Link {
                    next: Some(current),
                    prev,
                    linked: true,
                };
                links.entries[current.index()].prev = Some(id);
                match prev {
                    Some(p) => links.entries[p.index()].next = Some(id),
                    None => self.head = Some(id),
                }
                return;
            }
            cursor = links.entries[current.index()].next;
        }
        self.push_back(links, id);
    }

    /// Unlinks `id`, which must be on this list.
    pub fn remove<const N: usize>(&mut self, links: &mut Links<N>, id: ThreadId) {
        assert!(links.is_linked(id), "thread is not on a list");
        let Link { next, prev, .. } = links.entries[id.index()];
        match prev {
            Some(p) => links.entries[p.index()].next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => links.entries[n.index()].prev = prev,
            None => self.tail = prev,
        }
        links.entries[id.index()] = Link {
            next: None,
            prev: None,
            linked: false,
        };
    }

    pub fn pop_front<const N: usize>(&mut self, links: &mut Links<N>) -> Option<ThreadId> {
        let id = self.head?;
        self.remove(links, id);
        Some(id)
    }
}

impl Default for IdList {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn collect<const N: usize>(list: &IdList, links: &Links<N>) -> Vec<u16> {
        let mut out = Vec::new();
        let mut cursor = list.head();
        while let Some(id) = cursor {
            out.push(id.0);
            cursor = links.next(id);
        }
        out
    }

    #[test]
    fn keeps_fifo_order() {
        let mut links = Links::<4>::new();
        let mut list = IdList::new();
        for i in [2, 0, 3] {
            list.push_back(&mut links, ThreadId(i));
        }
        assert_eq!(collect(&list, &links), [2, 0, 3]);
        assert_eq!(list.pop_front(&mut links), Some(ThreadId(2)));
        assert_eq!(collect(&list, &links), [0, 3]);
    }

    #[test]
    fn removes_from_any_position() {
        for victim in 0..3 {
            let mut links = Links::<3>::new();
            let mut list = IdList::new();
            for i in 0..3 {
                list.push_back(&mut links, ThreadId(i));
            }
            list.remove(&mut links, ThreadId(victim));
            let expected: Vec<u16> = (0..3).filter(|&i| i != victim).collect();
            assert_eq!(collect(&list, &links), expected);
            assert!(!links.is_linked(ThreadId(victim)));
        }
    }

    #[test]
    fn removing_the_last_element_empties_the_list() {
        let mut links = Links::<1>::new();
        let mut list = IdList::new();
        list.push_back(&mut links, ThreadId(0));
        list.remove(&mut links, ThreadId(0));
        assert!(list.is_empty());
        list.push_back(&mut links, ThreadId(0));
        assert_eq!(collect(&list, &links), [0]);
    }

    #[test]
    fn insert_ordered_places_before_first_match() {
        let mut links = Links::<4>::new();
        let mut list = IdList::new();
        list.push_back(&mut links, ThreadId(1));
        list.push_back(&mut links, ThreadId(3));
        list.insert_ordered(&mut links, ThreadId(2), |c| c.0 > 2);
        list.insert_ordered(&mut links, ThreadId(0), |c| c.0 > 0);
        assert_eq!(collect(&list, &links), [0, 1, 2, 3]);
    }

    #[test]
    fn insert_ordered_with_no_match_appends() {
        let mut links = Links::<2>::new();
        let mut list = IdList::new();
        list.push_back(&mut links, ThreadId(0));
        list.insert_ordered(&mut links, ThreadId(1), |_| false);
        assert_eq!(collect(&list, &links), [0, 1]);
        list.remove(&mut links, ThreadId(1));
        list.push_back(&mut links, ThreadId(1));
        assert_eq!(collect(&list, &links), [0, 1]);
    }

    #[test]
    #[should_panic(expected = "already on a list")]
    fn double_insert_panics() {
        let mut links = Links::<1>::new();
        let mut list = IdList::new();
        list.push_back(&mut links, ThreadId(0));
        list.push_back(&mut links, ThreadId(0));
    }

    #[test]
    #[should_panic(expected = "not on a list")]
    fn removing_an_unlinked_thread_panics() {
        let mut links = Links::<1>::new();
        IdList::new().remove(&mut links, ThreadId(0));
    }
}
