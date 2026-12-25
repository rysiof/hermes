//! Which page goes when a frame is needed. Both here work from what a page's entry says: whether
//! it's been used since it was last asked, and if it's been written.
//!
//! What's a candidate at all is up to the caller, and pinned pages aren't: it's not only that they
//! must stay, but that asking about them can't be allowed to change anything. On hardware without an
//! accessed bit, clearing one means an access faults, which a pinned page promises never to do.

use crate::pagetable::Track;

/// What a policy can see of frames.
pub trait FrameView {
    /// How many frames there are, in use or not.
    fn frames(&self) -> usize;
    /// What the entry says, or `None` if this frame can't be chosen: free, busy or pinned.
    fn candidate(&mut self, frame: usize) -> Option<Track>;
    /// Marks a candidate as not used since now.
    fn clear_accessed(&mut self, frame: usize);
}

/// Chooses a frame to evict.
pub trait Eviction {
    /// A frame just got a page.
    fn added(&mut self, frame: usize);
    /// A frame lost its page, for whatever reason.
    fn removed(&mut self, frame: usize);
    /// Which frame to evict, of the candidates, if there are any. Accessed bits are only cleared on the
    /// way to choosing one: with several CPUs, it's the eviction that follows that has the others'
    /// TLBs forget the entries that said so.
    fn select(&mut self, view: &mut impl FrameView) -> Option<usize>;
}

/// Not recently used, as in Zephyr's `eviction/nru.c`: of the four classes of frame by those two bits,
/// the lowest with anything in it, which a dirty page will be above a clean one that was used no
/// more recently, as it costs a write. There's no timer to clear the bits periodically, which would
/// tie what this picks to how fast the host runs: every `period` selections are one period.
pub struct Nru {
    /// Where to start looking, which goes round, so that frames of a class take turns.
    cursor: usize,
    selections: u32,
    period: u32,
}

impl Nru {
    pub const fn new(period: u32) -> Self {
        Self {
            cursor: 0,
            selections: 0,
            period,
        }
    }

    fn age(view: &mut impl FrameView) {
        for frame in 0..view.frames() {
            if view.candidate(frame).is_some_and(|t| t.accessed) {
                view.clear_accessed(frame);
            }
        }
    }
}

impl Eviction for Nru {
    fn added(&mut self, _frame: usize) {}

    fn removed(&mut self, _frame: usize) {}

    fn select(&mut self, view: &mut impl FrameView) -> Option<usize> {
        let count = view.frames();
        let mut best = None;
        for offset in 0..count {
            let frame = (self.cursor + offset) % count;
            let Some(track) = view.candidate(frame) else {
                continue;
            };
            let class = u8::from(track.accessed) * 2 + u8::from(track.dirty);
            if best.is_none_or(|(_, b)| class < b) {
                best = Some((frame, class));
                if class == 0 {
                    break;
                }
            }
        }
        let (frame, class) = best?;
        self.cursor = (frame + 1) % count;
        self.selections += 1;
        // All candidates having been used says nothing about any of them, and neither will the next
        // selection, unless the slate is wiped now.
        if class >= 2 || self.selections >= self.period {
            self.selections = 0;
            Self::age(view);
        }
        Some(frame)
    }
}

/// Least recently used, as far as it can be seen, as in Zephyr's `eviction/lru.c`: nothing's told of
/// each access, only that there's been one since the last selection. So that's when each page's age
/// is updated, and pages seen in the same selection are of the same age, oldest frame number first.
pub struct Lru<const FRAMES: usize> {
    last_used: [u64; FRAMES],
    clock: u64,
}

impl<const FRAMES: usize> Lru<FRAMES> {
    pub const fn new() -> Self {
        Self {
            last_used: [0; FRAMES],
            clock: 0,
        }
    }
}

impl<const FRAMES: usize> Default for Lru<FRAMES> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const FRAMES: usize> Eviction for Lru<FRAMES> {
    fn added(&mut self, frame: usize) {
        self.clock += 1;
        self.last_used[frame] = self.clock;
    }

    fn removed(&mut self, frame: usize) {
        self.last_used[frame] = 0;
    }

    fn select(&mut self, view: &mut impl FrameView) -> Option<usize> {
        self.clock += 1;
        let mut best: Option<(usize, u64)> = None;
        for frame in 0..view.frames() {
            let Some(track) = view.candidate(frame) else {
                continue;
            };
            if track.accessed {
                self.last_used[frame] = self.clock;
                view.clear_accessed(frame);
            }
            let age = self.last_used[frame];
            if best.is_none_or(|(_, b)| age < b) {
                best = Some((frame, age));
            }
        }
        best.map(|(frame, _)| frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// Frames with bits, and which of them can be chosen.
    struct Model {
        track: Vec<Track>,
        candidate: Vec<bool>,
        cleared: Vec<usize>,
    }

    const CLEAN_UNUSED: Track = Track {
        accessed: false,
        dirty: false,
    };

    impl Model {
        fn new(frames: usize) -> Self {
            Self {
                track: vec![CLEAN_UNUSED; frames],
                candidate: vec![true; frames],
                cleared: Vec::new(),
            }
        }
    }

    impl FrameView for Model {
        fn frames(&self) -> usize {
            self.track.len()
        }
        fn candidate(&mut self, frame: usize) -> Option<Track> {
            self.candidate[frame].then_some(self.track[frame])
        }
        fn clear_accessed(&mut self, frame: usize) {
            assert!(self.candidate[frame], "only a candidate's bits may change");
            self.track[frame].accessed = false;
            self.cleared.push(frame);
        }
    }

    fn track(accessed: bool, dirty: bool) -> Track {
        Track { accessed, dirty }
    }

    #[test]
    fn nru_takes_the_lowest_class() {
        let mut nru = Nru::new(1000);
        let mut m = Model::new(4);
        m.track = vec![
            track(true, true),
            track(true, false),
            track(false, true),
            track(false, false),
        ];
        assert_eq!(nru.select(&mut m), Some(3), "not used, clean");
        m.candidate[3] = false;
        assert_eq!(nru.select(&mut m), Some(2), "not used, dirty");
        m.candidate[2] = false;
        assert_eq!(nru.select(&mut m), Some(1), "used, clean");
    }

    #[test]
    fn nru_ages_when_everything_has_been_used() {
        let mut nru = Nru::new(1000);
        let mut m = Model::new(3);
        m.track = vec![track(true, false); 3];
        assert!(nru.select(&mut m).is_some());
        assert_eq!(m.cleared.len(), 3);
        assert!(m.track.iter().all(|t| !t.accessed));
    }

    #[test]
    fn nru_ages_on_its_period_too() {
        let mut nru = Nru::new(2);
        let mut m = Model::new(3);
        m.track = vec![track(false, false), track(true, false), track(true, false)];
        assert_eq!(nru.select(&mut m), Some(0));
        assert!(m.cleared.is_empty());
        assert_eq!(nru.select(&mut m), Some(0));
        assert_eq!(m.cleared, vec![1, 2]);
    }

    #[test]
    fn nru_takes_turns_within_a_class() {
        let mut nru = Nru::new(1000);
        let mut m = Model::new(3);
        assert_eq!(nru.select(&mut m), Some(0));
        assert_eq!(nru.select(&mut m), Some(1));
        assert_eq!(nru.select(&mut m), Some(2));
        assert_eq!(nru.select(&mut m), Some(0));
    }

    #[test]
    fn neither_chooses_or_touches_what_is_not_a_candidate() {
        let mut m = Model::new(3);
        m.track = vec![track(true, false); 3];
        m.candidate = vec![false, true, false];
        assert_eq!(Nru::new(1).select(&mut m), Some(1));
        assert_eq!(m.cleared, vec![1]);
        let mut m = Model::new(3);
        m.track = vec![track(true, false); 3];
        m.candidate = vec![false, true, false];
        assert_eq!(Lru::<3>::new().select(&mut m), Some(1));
        assert_eq!(m.cleared, vec![1]);
        m.candidate = vec![false; 3];
        assert_eq!(Nru::new(1).select(&mut m), None);
        assert_eq!(Lru::<3>::new().select(&mut m), None);
    }

    #[test]
    fn lru_follows_use_between_selections() {
        let mut lru = Lru::<3>::new();
        let mut m = Model::new(3);
        lru.added(0);
        lru.added(1);
        lru.added(2);
        // With no use seen, the first to arrive goes.
        assert_eq!(lru.select(&mut m), Some(0));
        // Using it makes it the newest, so the next oldest goes.
        m.track[0].accessed = true;
        assert_eq!(lru.select(&mut m), Some(1));
        assert!(!m.track[0].accessed, "that use has been noted");
        // Now 1 is oldest of what was there, then 2, then 0.
        m.track[1].accessed = true;
        assert_eq!(lru.select(&mut m), Some(2));
        m.track[2].accessed = true;
        assert_eq!(lru.select(&mut m), Some(0));
    }

    /// Against the real thing: LRU's choice is never a page known to have been used more recently than
    /// another candidate that hasn't been since.
    #[test]
    fn lru_never_chooses_what_was_used_after_something_else_was() {
        let mut state = 77u64;
        let mut rand = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        const FRAMES: usize = 16;
        let mut lru = Lru::<FRAMES>::new();
        let mut m = Model::new(FRAMES);
        // The selection at which each was last seen used, or arrived.
        let mut seen = [0u64; FRAMES];
        let mut selection = 1;
        for (frame, seen) in seen.iter_mut().enumerate() {
            lru.added(frame);
            *seen = selection;
        }
        for _ in 0..4000 {
            for _ in 0..rand(5) {
                m.track[rand(FRAMES as u64) as usize].accessed = true;
            }
            selection += 1;
            for (track, seen) in m.track.iter().zip(&mut seen) {
                if track.accessed {
                    *seen = selection;
                }
            }
            let chosen = lru.select(&mut m).unwrap();
            let oldest = seen.iter().min().unwrap();
            assert_eq!(seen[chosen], *oldest, "frame {chosen} of {seen:?}");
            lru.removed(chosen);
            lru.added(chosen);
            seen[chosen] = selection;
        }
    }
}
