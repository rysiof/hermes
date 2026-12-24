//! A model of threads and memory, run against [`Pager`]. Each model thread does what the kernel's fault
//! path does, one step at a time, and a seeded chooser picks who goes next, so a thread can be
//! stopped wherever the real one would be blocked, with the lock released. Page contents are really
//! carried, frame to store and back, so what comes out is checked against what went in.

use super::eviction::{Lru, Nru};
use super::*;
use crate::testutil::Rng;
use std::vec;
use std::vec::Vec;

const PAGES: usize = 32;
const FRAMES: usize = 6;

/// Whether the hardware notes uses in the entry itself, or faults for software to.
#[derive(Clone, Copy, PartialEq)]
enum Tracking {
    Hardware,
    Software,
}

#[derive(Clone, Copy)]
struct Pte {
    frame: usize,
    track: Track,
    writable: bool,
}

struct Machine {
    tracking: Tracking,
    entries: Vec<Option<Pte>>,
    /// What's in each frame, and each slot of the store, by a tag and the writes it's had.
    frames: Vec<u64>,
    slots: Vec<u64>,
    /// What each page must hold when next read.
    truth: Vec<u64>,
}

impl PageHardware for Machine {
    fn track(&mut self, index: usize, _page: &Page) -> Track {
        self.entries[index].expect("a resident page has an entry").track
    }

    fn clear_accessed(&mut self, index: usize, _page: &Page) {
        self.entries[index]
            .as_mut()
            .expect("a resident page has an entry")
            .track
            .accessed = false;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Thread {
    /// About to access `page` as `kind`, writing `value` if that's a write.
    Access {
        page: usize,
        kind: Kind,
        value: u64,
    },
    /// Filling a frame for a page.
    Filling {
        page: usize,
        frame: usize,
        source: Source,
        kind: Kind,
        value: u64,
    },
    /// Writing a victim out, and when that's done, back to what it was doing.
    Writing {
        victim: usize,
        frame: usize,
        slot: usize,
        then: (usize, Kind, u64),
    },
    Idle,
}

struct Model<E> {
    pager: Pager<PAGES, FRAMES, 1, 2, E>,
    machine: Machine,
    threads: Vec<Thread>,
    rng: Rng,
    accesses: u64,
    expected_faults: u64,
}

impl<E: Eviction> Model<E> {
    fn new(policy: E, tracking: Tracking, threads: usize, seed: u64) -> Self {
        let mut pager = Pager::new(policy);
        pager.init(FRAMES, PAGES);
        pager.map(0, PAGES, Attr::KernelData, 0, false, true).unwrap();
        Self {
            pager,
            machine: Machine {
                tracking,
                entries: vec![None; PAGES],
                frames: vec![0xdead; FRAMES],
                slots: vec![0xbeef; PAGES],
                truth: vec![0; PAGES],
            },
            threads: vec![Thread::Idle; threads],
            rng: Rng::new(seed),
            accesses: 0,
            expected_faults: 0,
        }
    }

    /// What the MMU does with an access: true if it worked, with no fault.
    fn mmu_access(&mut self, page: usize, kind: Kind, value: u64) -> bool {
        let tracking = self.machine.tracking;
        let Some(pte) = self.machine.entries[page].as_mut() else {
            return false;
        };
        if tracking == Tracking::Software && (!pte.track.accessed || (kind == Kind::Write && !pte.track.dirty)) {
            return false;
        }
        assert!(pte.writable || kind != Kind::Write);
        pte.track.accessed = true;
        let frame = pte.frame;
        if kind == Kind::Write {
            pte.track.dirty = true;
            self.machine.frames[frame] = value;
            self.machine.truth[page] = value;
        } else {
            assert_eq!(
                self.machine.frames[frame], self.machine.truth[page],
                "page {page} lost what was last written to it"
            );
        }
        self.accesses += 1;
        true
    }

    /// Runs one step of one thread, as far as the real one would go under one hold of the lock.
    fn step(&mut self, thread: usize) {
        match self.threads[thread] {
            Thread::Idle => {
                let page = self.rng.below(PAGES as u64) as usize;
                let kind = if self.rng.below(3) == 0 {
                    Kind::Write
                } else {
                    Kind::Read
                };
                let value = self.rng.next();
                self.threads[thread] = Thread::Access { page, kind, value };
            }
            Thread::Access { page, kind, value } => {
                if self.mmu_access(page, kind, value) {
                    self.threads[thread] = Thread::Idle;
                    return;
                }
                self.expected_faults += 1;
                match self.pager.fault(page, kind, Requester::Kernel(None)) {
                    Step::Refuse => panic!("a page that's mapped was refused"),
                    Step::Touch => {
                        let pte = self.machine.entries[page].as_mut().unwrap();
                        pte.track.accessed = true;
                        pte.track.dirty |= kind == Kind::Write;
                    }
                    Step::Wait => {}
                    Step::Fill { frame, source } => {
                        self.threads[thread] = Thread::Filling {
                            page,
                            frame,
                            source,
                            kind,
                            value,
                        };
                    }
                    Step::NeedFrame => self.make_frame(thread, page, kind, value),
                }
            }
            Thread::Filling {
                page,
                frame,
                source,
                kind,
                value,
            } => {
                assert!(self.machine.entries[page].is_none(), "a page being filled has no entry");
                match source {
                    Source::Zero => self.machine.frames[frame] = 0,
                    Source::Nothing => panic!("nothing here asks for that"),
                    Source::Store(slot) => self.machine.frames[frame] = self.machine.slots[slot],
                }
                self.pager.filled(page);
                // Dirty only by the write that brought it here. The access is retried on the way out.
                self.machine.entries[page] = Some(Pte {
                    frame,
                    track: Track {
                        accessed: true,
                        dirty: kind == Kind::Write,
                    },
                    writable: true,
                });
                self.threads[thread] = Thread::Access { page, kind, value };
            }
            Thread::Writing {
                victim,
                frame,
                slot,
                then,
            } => {
                assert!(self.machine.entries[victim].is_none());
                self.machine.slots[slot] = self.machine.frames[frame];
                self.pager.written(victim);
                let (page, kind, value) = then;
                self.threads[thread] = Thread::Access { page, kind, value };
            }
        }
    }

    fn make_frame(&mut self, thread: usize, page: usize, kind: Kind, value: u64) {
        match self.pager.choose_victim(&mut self.machine) {
            Victim::Page(victim) => {
                assert!(self.pager.evictable(victim));
                assert_ne!(self.pager.page(victim).pins(), 0xffff);
                // Gone from the page tables first, with the entry as it was at the last moment.
                let pte = self.machine.entries[victim].take().expect("a victim has an entry");
                match self.pager.evict(victim, pte.track) {
                    Evicted::Done => {
                        assert_eq!(
                            self.machine.frames[pte.frame], self.machine.truth[victim],
                            "dropped page {victim} without a copy"
                        );
                    }
                    Evicted::Write { frame, slot } => {
                        self.threads[thread] = Thread::Writing {
                            victim,
                            frame,
                            slot,
                            then: (page, kind, value),
                        };
                    }
                }
            }
            Victim::Wait => {}
            Victim::None => panic!("all pinned, which this model doesn't do"),
        }
    }

    fn run(&mut self, steps: usize) {
        for _ in 0..steps {
            let thread = self.rng.below(self.threads.len() as u64) as usize;
            self.step(thread);
            assert_eq!(self.pager.check(), Ok(()));
            let resident = self.machine.entries.iter().flatten().count();
            assert!(resident <= FRAMES);
        }
    }
}

#[test]
fn contents_survive_any_interleaving() {
    for seed in 1..8 {
        for threads in [1, 2, 5] {
            for tracking in [Tracking::Hardware, Tracking::Software] {
                let stats = stress_counting(Nru::new(16), tracking, threads, seed);
                assert!(stats.evictions() > 100, "{stats:?}");
                assert!(stats.dirty_evictions > 0 && stats.clean_evictions > 0, "{stats:?}");
                let stats = stress_counting(Lru::<FRAMES>::new(), tracking, threads, seed);
                assert!(stats.evictions() > 100, "{stats:?}");
            }
        }
    }
}

fn stress_counting(policy: impl Eviction, tracking: Tracking, threads: usize, seed: u64) -> Stats {
    let mut model = Model::new(policy, tracking, threads, seed);
    model.run(60_000);
    assert!(model.accesses > 5_000, "only {}", model.accesses);
    model.pager.stats
}

fn single_frame_pager() -> Pager<4, 2, 1, 1, Nru> {
    let mut pager = Pager::new(Nru::new(4));
    pager.init(2, 4);
    pager.map(0, 4, Attr::KernelData, 0, false, true).unwrap();
    pager
}

struct AllClean;

impl PageHardware for AllClean {
    fn track(&mut self, _index: usize, _page: &Page) -> Track {
        Track {
            accessed: false,
            dirty: false,
        }
    }
    fn clear_accessed(&mut self, _index: usize, _page: &Page) {}
}

const WHO: Requester = Requester::Kernel(None);
const USED_CLEAN: Track = Track {
    accessed: true,
    dirty: false,
};

fn bring_in<const P: usize, const F: usize, const W: usize, const S: usize, E: Eviction>(
    pager: &mut Pager<P, F, W, S, E>,
    page: usize,
) -> usize {
    let Step::Fill { frame, .. } = pager.fault(page, Kind::Read, WHO) else {
        panic!("expected to fill");
    };
    pager.filled(page);
    frame
}

#[test]
fn a_fresh_page_is_cleared_and_a_stored_one_read_back() {
    let mut pager = single_frame_pager();
    assert!(matches!(
        pager.fault(0, Kind::Read, WHO),
        Step::Fill {
            source: Source::Zero,
            ..
        }
    ));
    pager.filled(0);
    assert_eq!(pager.fault(0, Kind::Read, WHO), Step::Touch);
    let Evicted::Write { frame, slot } = pager.evict(0, Track::USED) else {
        panic!("it was dirty");
    };
    assert_eq!(pager.free_frames(), 1, "the frame isn't free until it's written");
    pager.written(0);
    assert_eq!(pager.free_frames(), 2);
    assert_eq!(
        pager.fault(0, Kind::Read, WHO),
        Step::Fill {
            frame: 1,
            source: Source::Store(slot)
        }
    );
    let _ = frame;
    assert_eq!(pager.stats.page_ins, 1);
    assert_eq!(pager.stats.zero_fills, 1);
    assert_eq!(pager.stats.dirty_evictions, 1);
}

#[test]
fn an_unwritten_page_needs_no_write_and_stays_as_it_was() {
    let mut pager = single_frame_pager();
    bring_in(&mut pager, 0);
    // Never written, so what it holds is what it held: zeros, so it can start again.
    assert_eq!(pager.evict(0, USED_CLEAN), Evicted::Done);
    assert_eq!(pager.page(0).state, State::Fresh);
    assert_eq!(pager.stats.clean_evictions, 1);
    // One that's been written out and read back has the store's copy to fall back on.
    bring_in(&mut pager, 0);
    assert!(matches!(pager.evict(0, Track::USED), Evicted::Write { .. }));
    pager.written(0);
    bring_in(&mut pager, 0);
    assert_eq!(pager.evict(0, USED_CLEAN), Evicted::Done);
    assert_eq!(pager.page(0).state, State::Stored);
}

#[test]
fn another_thread_waits_for_a_page_on_its_way_in_or_out() {
    let mut pager = single_frame_pager();
    assert!(matches!(pager.fault(0, Kind::Read, WHO), Step::Fill { .. }));
    assert_eq!(pager.fault(0, Kind::Read, WHO), Step::Wait, "on its way in");
    assert_eq!(pager.fault(0, Kind::Write, WHO), Step::Wait);
    pager.filled(0);
    assert_eq!(pager.fault(0, Kind::Read, WHO), Step::Touch);
    assert!(matches!(pager.evict(0, Track::USED), Evicted::Write { .. }));
    assert_eq!(pager.fault(0, Kind::Write, WHO), Step::Wait, "on its way out");
    pager.written(0);
    assert!(matches!(
        pager.fault(0, Kind::Write, WHO),
        Step::Fill {
            source: Source::Store(_),
            ..
        }
    ));
}

#[test]
fn busy_and_pinned_frames_are_never_chosen() {
    let mut pager = single_frame_pager();
    bring_in(&mut pager, 0);
    assert!(matches!(pager.fault(1, Kind::Read, WHO), Step::Fill { .. }));
    assert_eq!(pager.fault(2, Kind::Read, WHO), Step::NeedFrame);
    // Page 0 is the only candidate, as 1 is busy.
    assert_eq!(pager.choose_victim(&mut AllClean), Victim::Page(0));
    pager.pin(0).unwrap();
    // No candidate now, but what's busy will finish.
    assert_eq!(pager.choose_victim(&mut AllClean), Victim::Wait);
    pager.filled(1);
    assert_eq!(pager.choose_victim(&mut AllClean), Victim::Page(1));
    pager.unpin(0);
    assert_eq!(pager.check(), Ok(()));
}

#[test]
fn the_last_frame_cannot_be_pinned() {
    let mut pager = single_frame_pager();
    bring_in(&mut pager, 0);
    bring_in(&mut pager, 1);
    pager.pin(0).unwrap();
    pager.pin(0).unwrap();
    assert_eq!(pager.pin(1), Err(PageError::Pinned));
    pager.unpin(0);
    // Still pinned once.
    assert_eq!(pager.pin(1), Err(PageError::Pinned));
    pager.unpin(0);
    pager.pin(1).unwrap();
    assert_eq!(pager.choose_victim(&mut AllClean), Victim::Page(0));
}

#[test]
fn nothing_to_evict_is_said_rather_than_waited_for() {
    let mut pager: Pager<4, 1, 1, 1, Nru> = Pager::new(Nru::new(4));
    pager.init(1, 4);
    pager.map(0, 4, Attr::KernelData, 0, false, true).unwrap();
    assert_eq!(pager.choose_victim(&mut AllClean), Victim::None);
}

#[test]
fn who_may_reach_what() {
    let mut pager: Pager<8, 2, 1, 1, Nru> = Pager::new(Nru::new(4));
    pager.init(2, 8);
    pager.map(0, 1, Attr::KernelData, 0, false, true).unwrap();
    pager.map(1, 1, Attr::UserData, 3 + 1, false, true).unwrap();
    pager.map(2, 1, Attr::UserReadOnly, 3 + 1, false, true).unwrap();
    pager.map(3, 1, Attr::UserCode, 3 + 1, false, true).unwrap();
    pager.map(4, 1, Attr::KernelCode, 0, false, true).unwrap();
    pager.map(5, 1, Attr::KernelReadOnly, 0, false, true).unwrap();
    let may = |pager: &mut Pager<8, 2, 1, 1, Nru>, page, kind, who| {
        let step = pager.fault(page, kind, who);
        if step != Step::Refuse {
            // Back as it was, so each question is asked of the same state.
            if let Step::Fill { .. } = step {
                pager.filled(page);
                pager.evict(page, USED_CLEAN);
            }
            true
        } else {
            false
        }
    };
    let user = Requester::User(3);
    let other = Requester::User(2);
    let kernel_for_it = Requester::Kernel(Some(3));
    let kernel_for_other = Requester::Kernel(Some(2));
    let kernel = Requester::Kernel(None);
    // User data: its own domain only, and the kernel only when working for that domain.
    assert!(may(&mut pager, 1, Kind::Write, user));
    assert!(!may(&mut pager, 1, Kind::Read, other));
    assert!(may(&mut pager, 1, Kind::Write, kernel_for_it));
    assert!(!may(&mut pager, 1, Kind::Read, kernel_for_other));
    assert!(!may(&mut pager, 1, Kind::Read, kernel));
    assert!(!may(&mut pager, 1, Kind::Execute, user));
    // Read only means that, to everyone.
    assert!(may(&mut pager, 2, Kind::Read, user));
    assert!(!may(&mut pager, 2, Kind::Write, user));
    assert!(!may(&mut pager, 2, Kind::Write, kernel_for_it));
    // User code is for user mode to run.
    assert!(may(&mut pager, 3, Kind::Execute, user));
    assert!(!may(&mut pager, 3, Kind::Write, user));
    assert!(!may(&mut pager, 3, Kind::Execute, kernel_for_it));
    // The kernel's are the kernel's.
    assert!(!may(&mut pager, 0, Kind::Read, user));
    assert!(may(&mut pager, 0, Kind::Write, kernel));
    assert!(may(&mut pager, 0, Kind::Read, kernel_for_other));
    assert!(may(&mut pager, 4, Kind::Execute, kernel));
    assert!(!may(&mut pager, 4, Kind::Write, kernel));
    assert!(!may(&mut pager, 5, Kind::Write, kernel));
    // Nothing there, nothing doing.
    assert!(!may(&mut pager, 6, Kind::Read, kernel));
    // Except for managing it.
    assert!(may(&mut pager, 5, Kind::Read, Requester::Manager));
}

#[test]
fn mapping_needs_room_in_the_store_and_unmapping_gives_it_back() {
    let mut pager: Pager<8, 2, 1, 1, Nru> = Pager::new(Nru::new(4));
    pager.init(2, 3);
    assert_eq!(
        pager.map(0, 4, Attr::KernelData, 0, false, true),
        Err(PageError::NoStore)
    );
    pager.map(0, 3, Attr::KernelData, 0, false, true).unwrap();
    assert_eq!(
        pager.map(3, 1, Attr::KernelData, 0, false, true),
        Err(PageError::NoStore)
    );
    bring_in(&mut pager, 0);
    assert_eq!(pager.check_unmap(0), Ok(Some(true)));
    pager.pin(0).unwrap();
    assert_eq!(pager.check_unmap(0), Err(PageError::Pinned));
    pager.unpin(0);
    pager.unmap(0);
    assert_eq!(pager.free_frames(), 2);
    assert_eq!(pager.free_slots(), 1);
    assert_eq!(pager.check_unmap(0), Err(PageError::NotMapped));
    assert_eq!(pager.check_unmap(1), Ok(Some(false)));
    pager.map(3, 1, Attr::KernelData, 0, false, true).unwrap();
    // A busy page has to finish first.
    assert!(matches!(pager.fault(1, Kind::Read, WHO), Step::Fill { .. }));
    assert_eq!(pager.check_unmap(1), Ok(None));
    pager.filled(1);
    assert_eq!(pager.check(), Ok(()));
}

#[test]
fn uninit_pages_are_filled_with_nothing_until_they_hold_something() {
    let mut pager: Pager<2, 1, 1, 1, Nru> = Pager::new(Nru::new(4));
    pager.init(1, 2);
    pager.map(0, 1, Attr::KernelData, 0, true, true).unwrap();
    assert!(matches!(
        pager.fault(0, Kind::Write, WHO),
        Step::Fill {
            source: Source::Nothing,
            ..
        }
    ));
    pager.filled(0);
    assert_eq!(pager.stats.zero_fills, 0);
    assert!(matches!(pager.evict(0, Track::USED), Evicted::Write { .. }));
    pager.written(0);
    assert!(matches!(
        pager.fault(0, Kind::Read, WHO),
        Step::Fill {
            source: Source::Store(_),
            ..
        }
    ));
}

/// A race the states are there to prevent, run by hand: a write that comes while the victim's being
/// written out mustn't be lost, however the write-out ends.
#[test]
fn a_write_during_write_out_waits_and_then_lands_on_what_came_back() {
    let mut model = Model::new(Nru::new(16), Tracking::Hardware, 2, 1);
    let m = &mut model;
    m.threads[0] = Thread::Access {
        page: 0,
        kind: Kind::Write,
        value: 11,
    };
    while m.threads[0] != Thread::Idle {
        m.step(0);
    }
    // Fill every other frame, so what comes next has to evict.
    for page in 1..FRAMES {
        m.threads[0] = Thread::Access {
            page,
            kind: Kind::Read,
            value: 0,
        };
        while m.threads[0] != Thread::Idle {
            m.step(0);
        }
    }
    let victim_entry = m.machine.entries.iter().position(Option::is_some);
    assert!(victim_entry.is_some());
    // Thread 0 starts evicting page 0, which has been written, and is left in the middle of it.
    m.threads[0] = Thread::Writing {
        victim: 0,
        frame: 0,
        slot: 0,
        then: (0, Kind::Read, 0),
    };
    let pte = m.machine.entries[0].take().unwrap();
    assert!(pte.track.dirty);
    let Evicted::Write { frame, slot } = m.pager.evict(0, pte.track) else {
        panic!("it was written");
    };
    m.threads[0] = Thread::Writing {
        victim: 0,
        frame,
        slot,
        then: (0, Kind::Read, 0),
    };
    // Thread 1 writes to it meanwhile: there's no entry, and it has to wait.
    m.threads[1] = Thread::Access {
        page: 0,
        kind: Kind::Write,
        value: 22,
    };
    m.step(1);
    assert_eq!(
        m.threads[1],
        Thread::Access {
            page: 0,
            kind: Kind::Write,
            value: 22
        }
    );
    assert_eq!(m.machine.truth[0], 11);
    // The write-out finishes, and then the write gets its turn.
    m.step(0);
    while m.threads[1] != Thread::Idle {
        m.step(1);
    }
    assert_eq!(m.machine.truth[0], 22);
    assert_eq!(m.machine.slots[slot], 11, "what was written out was from before");
    m.threads[0] = Thread::Access {
        page: 0,
        kind: Kind::Read,
        value: 0,
    };
    while m.threads[0] != Thread::Idle {
        m.step(0);
    }
}

#[test]
fn what_was_written_before_a_page_was_made_read_only_still_gets_written_out() {
    let mut pager = single_frame_pager();
    bring_in(&mut pager, 0);
    // Its entry said dirty, but won't once it's read-only.
    pager.set_attr(0, Attr::KernelReadOnly, Some(Track::USED));
    assert!(matches!(pager.evict(0, USED_CLEAN), Evicted::Write { .. }));
    pager.written(0);
    // That's dealt with now, so another clean eviction is that.
    bring_in(&mut pager, 0);
    assert_eq!(pager.evict(0, USED_CLEAN), Evicted::Done);
}

#[test]
fn locked_pages_need_no_store() {
    let mut pager: Pager<4, 2, 1, 1, Nru> = Pager::new(Nru::new(4));
    pager.init(2, 0);
    assert_eq!(
        pager.map(0, 1, Attr::KernelData, 0, false, true),
        Err(PageError::NoStore)
    );
    pager.map(0, 1, Attr::KernelData, 0, false, false).unwrap();
    assert!(pager.locked_for_good(0));
    bring_in(&mut pager, 0);
    pager.pin(0).unwrap();
    pager.unpin(0);
    pager.unmap(0);
    assert_eq!(pager.free_frames(), 2);
}

#[test]
fn a_locked_page_no_longer_pinned_is_on_its_way_out_and_never_a_victim() {
    let mut pager: Pager<4, 3, 1, 1, Nru> = Pager::new(Nru::new(4));
    pager.init(3, 1);
    pager.map(0, 1, Attr::KernelData, 0, false, false).unwrap();
    pager.map(1, 1, Attr::KernelData, 0, false, true).unwrap();
    bring_in(&mut pager, 0);
    bring_in(&mut pager, 1);
    pager.pin(0).unwrap();
    // As its mapping is taken away, or as one that couldn't have all of its pins is given up.
    pager.unpin(0);
    assert!(!pager.evictable(0), "it has no place in the store to go to");
    assert_eq!(pager.choose_victim(&mut AllClean), Victim::Page(1));
    // With nobody else to choose, its frame is about to be free.
    pager.pin(1).unwrap();
    assert_eq!(pager.choose_victim(&mut AllClean), Victim::Wait);
    pager.unmap(0);
    assert_eq!(pager.choose_victim(&mut AllClean), Victim::None);
    pager.check().unwrap();
}

#[test]
fn a_locked_page_made_read_only_after_a_write_is_still_locked_and_can_go() {
    let mut pager: Pager<4, 2, 1, 1, Nru> = Pager::new(Nru::new(4));
    pager.init(2, 1);
    pager.map(0, 1, Attr::KernelData, 0, false, false).unwrap();
    bring_in(&mut pager, 0);
    pager.pin(0).unwrap();
    // Written, says its entry, as it's made read-only. There's no store for it to matter to.
    pager.set_attr(0, Attr::KernelReadOnly, Some(Track::USED));
    assert!(pager.locked_for_good(0), "it's as locked as it was");
    pager.unpin(0);
    pager.unmap(0);
    assert_eq!(pager.free_frames(), 2);
    assert_eq!(
        pager.free_slots(),
        1,
        "and gave back no place in the store, having had none"
    );
    pager.check().unwrap();
}
