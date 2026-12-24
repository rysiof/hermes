//! Demand paging's decisions: what state each page is in, what a fault on it has to do next, and
//! which frame has to go. As in Zephyr's `kernel/mmu.c`, with no hardware in sight.
//!
//! Everything here happens under the kernel's lock, and all of it is quick. Anything that takes time
//! (reading or writing a store, clearing a page) comes back to the caller as a step to take with the
//! lock released, during which other threads run, and can fault on the same page. So the states
//! that make that safe are the heart of this:
//!
//! - [`State::PagingIn`] and [`State::PagingOut`] are *busy*: a page on its way, with a frame set
//!   aside for it, and no mapping. Any other thread that wants it waits, whichever way it's going,
//!   then looks again.
//! - A victim's mapping goes first of all, with its entry read as it goes, and the TLB's copy gone,
//!   all under one hold of the lock: [`Pager::evict`] takes the dirty bit from that last entry. So
//!   nobody can write to what's about to be written out, and a write just before the entry
//!   was taken can't be lost. Then it's busy until the write's done.
//! - A frame in use for one of those is not a candidate. Neither is a pinned page, nor one with no place in
//!   the store, which is only ever unpinned on its way to being unmapped.
//!
//! The owner of a step has to finish it: nothing else can take a page out of a busy state.

pub mod eviction;
pub mod spurious;
pub mod store;

use crate::pagetable::{Attr, Track};
use crate::vmem::Bitmap;
use eviction::{Eviction, FrameView};

/// What a page is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// No mapping.
    Unmapped,
    /// Mapped, never touched since it last held anything: contents aren't anywhere.
    Fresh,
    /// In the store.
    Stored,
    /// In a frame, and has an entry in the page tables.
    Resident,
    /// A frame's set aside and it's being filled.
    PagingIn,
    /// It's in a frame that has no mapping, being written out.
    PagingOut,
}

/// Everything known of one virtual page. No padding, so a static of these stays all zeros in `.bss`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Page {
    pub state: State,
    pub attr: Attr,
    /// Fresh pages don't need clearing. Not for user mode, as `MapFlags` says.
    uninit: bool,
    /// The store holds what this page had when it was last written out, unless `changed`.
    stored: bool,
    /// Who can't let this go. Each counted pin also keeps the page resident.
    pins: u16,
    /// Zero for the kernel's, and a domain's number plus one for one of theirs.
    pub owner: u16,
    frame: u32,
    /// Its place in the store. Reserved along with the mapping, so that there's always room. The top bit
    /// says it's been written, as its entry can't say, since it was made read-only.
    slot: u32,
}

/// See [`Page::slot`].
const SLOT_CHANGED: u32 = 1 << 31;
/// A page that's staying in memory, with no use for a place in the store.
const NO_SLOT: u32 = SLOT_CHANGED - 1;

impl Page {
    const UNMAPPED: Self = Self {
        state: State::Unmapped,
        attr: Attr::KernelCode,
        uninit: false,
        stored: false,
        pins: 0,
        owner: 0,
        frame: 0,
        slot: 0,
    };

    pub const fn frame(&self) -> usize {
        self.frame as usize
    }

    pub const fn pins(&self) -> u16 {
        self.pins
    }

    fn busy(&self) -> bool {
        matches!(self.state, State::PagingIn | State::PagingOut)
    }

    /// In memory, with nothing keeping it there, and with somewhere else to be.
    fn evictable(&self) -> bool {
        self.state == State::Resident && self.pins == 0 && self.slot != NO_SLOT
    }
}

/// What the access that faulted was doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Read,
    Write,
    Execute,
}

/// Who wants a page, for deciding if they can have it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Requester {
    /// Code in user mode, of the domain whose number's given.
    User(u16),
    /// The kernel, on behalf of a thread of the domain whose number's given, if it's such a thread.
    Kernel(Option<u16>),
    /// The kernel managing memory, as for a pin, for whom the mapping's own rules don't count.
    Manager,
}

/// What's to be done about a fault, or asked of a page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// This isn't allowed, or there's nothing there. Not a problem of paging's.
    Refuse,
    /// It's resident. Update its entry to say it's been used, as it's what faulted if it's not stale.
    Touch,
    /// It's on its way somewhere. Wait for something to finish, then ask again.
    Wait,
    /// It needs `frame`, set aside for it now, to be filled from `source`, then [`Pager::filled`].
    Fill { frame: usize, source: Source },
    /// There's no frame: make one with [`Pager::choose_victim`] and ask again.
    NeedFrame,
}

/// Where a page's contents are to come from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Zero,
    /// There's nothing to do: the mapping asked not to be cleared.
    Nothing,
    Store(usize),
}

/// Who's to be evicted, if there's anyone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Victim {
    Page(usize),
    /// Nobody now, but frames are on their way to being free: wait, and ask again.
    Wait,
    /// All frames are pinned.
    None,
}

/// What comes after a page has gone from the page tables.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Evicted {
    /// All done: a frame's free.
    Done,
    /// The frame's contents must go to the store, then [`Pager::written`].
    Write { frame: usize, slot: usize },
}

/// Why a request to change pages couldn't be done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PageError {
    /// Pinned, by someone else or too many times, or that many pins wouldn't leave a frame to page with.
    Pinned,
    NotMapped,
    /// Not enough room in the store for what's being mapped.
    NoStore,
}

/// Counts of what's happened, as `k_mem_paging_stats_t`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Stats {
    /// Faults that paging handled.
    pub faults: u64,
    /// Faults on a page that was busy, which then waited.
    pub busy_waits: u64,
    /// Of `faults`, those that only had to note that a page had been used or written.
    pub soft_faults: u64,
    /// Pages cleared for first use.
    pub zero_fills: u64,
    /// Pages read from the store.
    pub page_ins: u64,
    /// Pages evicted without writing, as the store or nothing at all has what they hold.
    pub clean_evictions: u64,
    /// Pages evicted by writing them to the store.
    pub dirty_evictions: u64,
}

impl Stats {
    pub const fn new() -> Self {
        Self {
            faults: 0,
            busy_waits: 0,
            soft_faults: 0,
            zero_fills: 0,
            page_ins: 0,
            clean_evictions: 0,
            dirty_evictions: 0,
        }
    }

    pub const fn evictions(&self) -> u64 {
        self.clean_evictions + self.dirty_evictions
    }
}

/// What a policy needs of the hardware, about a page that's resident.
pub trait PageHardware {
    /// What its entry says.
    fn track(&mut self, index: usize, page: &Page) -> Track;
    /// Rewrites its entry to say it's not been used, leaving whether it's been written.
    fn clear_accessed(&mut self, index: usize, page: &Page);
}

const NO_PAGE: u32 = u32::MAX;

/// All of paging's state, for `PAGES` virtual pages and `FRAMES` frames of memory.
pub struct Pager<const PAGES: usize, const FRAMES: usize, const FRAME_WORDS: usize, const SLOT_WORDS: usize, E> {
    pages: [Page; PAGES],
    /// Which page each frame's for, whether resident or busy.
    frame_page: [u32; FRAMES],
    frames: Bitmap<FRAME_WORDS>,
    slots: Bitmap<SLOT_WORDS>,
    policy: E,
    pinned: usize,
    busy: usize,
    pub stats: Stats,
}

impl<const PAGES: usize, const FRAMES: usize, const FRAME_WORDS: usize, const SLOT_WORDS: usize, E: Eviction>
    Pager<PAGES, FRAMES, FRAME_WORDS, SLOT_WORDS, E>
{
    pub const fn new(policy: E) -> Self {
        Self {
            pages: [Page::UNMAPPED; PAGES],
            frame_page: [NO_PAGE; FRAMES],
            frames: Bitmap::new(),
            slots: Bitmap::new(),
            policy,
            pinned: 0,
            busy: 0,
            stats: Stats::new(),
        }
    }

    /// How many frames there really are, and how many pages the store holds.
    pub fn init(&mut self, frames: usize, slots: usize) {
        assert!(frames <= FRAMES);
        self.frames.init(frames);
        self.slots.init(slots);
    }

    /// Grows the store's room: a store can arrive after boot, and they can't be told apart.
    pub fn set_slots(&mut self, slots: usize) {
        self.slots.init(slots);
    }

    pub fn page(&self, page: usize) -> &Page {
        &self.pages[page]
    }

    pub fn free_frames(&self) -> usize {
        self.frames.free_count()
    }

    pub fn free_slots(&self) -> usize {
        self.slots.free_count()
    }

    /// Makes pages exist, none of them in memory. All or nothing. Those that will never leave memory
    /// don't have to have a place in the store.
    pub fn map(
        &mut self,
        first: usize,
        count: usize,
        attr: Attr,
        owner: u16,
        uninit: bool,
        needs_store: bool,
    ) -> Result<(), PageError> {
        if needs_store && self.slots.free_count() < count {
            return Err(PageError::NoStore);
        }
        for page in first..first + count {
            let slot = if needs_store {
                self.slots.alloc().expect("just counted") as u32
            } else {
                NO_SLOT
            };
            let p = &mut self.pages[page];
            assert_eq!(p.state, State::Unmapped, "mapping over a mapping");
            *p = Page {
                state: State::Fresh,
                attr,
                uninit,
                stored: false,
                pins: 0,
                owner,
                frame: 0,
                slot,
            };
        }
        Ok(())
    }

    /// Changes what a page allows. A resident one's entry is the caller's to change, and `track` is
    /// what it says before that, as what's written has to be remembered when an entry can't say so.
    pub fn set_attr(&mut self, page: usize, attr: Attr, track: Option<Track>) {
        let p = &mut self.pages[page];
        p.attr = attr;
        // Only of a page that can go to the store, as that's all it's for, and one that can't is known
        // by having no place there, and nothing else, in the same field.
        if track.is_some_and(|t| t.dirty) && p.slot != NO_SLOT {
            p.slot |= SLOT_CHANGED;
        }
    }

    fn allows(page: &Page, kind: Kind, who: Requester) -> bool {
        let domain_of = |domain: u16| domain + 1;
        let (user_page, writable, executable) = match page.attr {
            Attr::KernelCode => (false, false, true),
            Attr::KernelReadOnly => (false, false, false),
            Attr::KernelData | Attr::KernelDevice => (false, true, false),
            Attr::UserCode => (true, false, true),
            Attr::UserReadOnly => (true, false, false),
            Attr::UserData => (true, true, false),
        };
        let allowed_kind = match kind {
            Kind::Read => true,
            Kind::Write => writable,
            Kind::Execute => executable,
        };
        match who {
            Requester::Manager => true,
            Requester::User(domain) => allowed_kind && user_page && page.owner == domain_of(domain),
            // The kernel never runs what's in a user's memory. Its data, it only reaches for that
            // domain's threads, as no other root has the entries.
            Requester::Kernel(domain) => {
                allowed_kind
                    && (kind != Kind::Execute || !user_page)
                    && (!user_page || domain.is_some_and(|d| page.owner == domain_of(d)))
            }
        }
    }

    /// Whether a page has nothing to offer this access, having changed nothing to find that out.
    pub fn refuses(&self, page: usize, kind: Kind, who: Requester) -> bool {
        let p = &self.pages[page];
        p.state == State::Unmapped || !Self::allows(p, kind, who)
    }

    /// Whether this page can't ever leave memory.
    pub fn locked_for_good(&self, page: usize) -> bool {
        self.pages[page].slot == NO_SLOT
    }

    /// Decides what a fault, or a thread that needs a page in memory, has to do next. When this says to
    /// wait, or to make a frame, it's to be asked again afterwards.
    pub fn fault(&mut self, page: usize, kind: Kind, who: Requester) -> Step {
        let p = &self.pages[page];
        if p.state == State::Unmapped || !Self::allows(p, kind, who) {
            return Step::Refuse;
        }
        match p.state {
            State::Unmapped => Step::Refuse,
            State::Resident => Step::Touch,
            State::PagingIn | State::PagingOut => Step::Wait,
            State::Fresh | State::Stored => {
                let Some(frame) = self.frames.alloc() else {
                    return Step::NeedFrame;
                };
                let p = &mut self.pages[page];
                let source = if p.state == State::Stored {
                    Source::Store((p.slot & !SLOT_CHANGED) as usize)
                } else if p.uninit {
                    Source::Nothing
                } else {
                    Source::Zero
                };
                p.state = State::PagingIn;
                p.frame = frame as u32;
                self.frame_page[frame] = page as u32;
                self.busy += 1;
                match source {
                    Source::Store(_) => self.stats.page_ins += 1,
                    Source::Zero => self.stats.zero_fills += 1,
                    Source::Nothing => {}
                }
                Step::Fill { frame, source }
            }
        }
    }

    /// The page from [`Step::Fill`] is ready. Its entry is the caller's to write, marked used.
    pub fn filled(&mut self, page: usize) {
        let p = &mut self.pages[page];
        assert_eq!(p.state, State::PagingIn);
        p.state = State::Resident;
        self.busy -= 1;
        self.policy.added(p.frame as usize);
    }

    /// Chooses who goes to make a frame, leaving all in place.
    pub fn choose_victim(&mut self, hardware: &mut impl PageHardware) -> Victim {
        let mut view = View {
            pages: &self.pages,
            frame_page: &self.frame_page,
            frames: self.frames.len(),
            hardware,
        };
        match self.policy.select(&mut view) {
            Some(frame) => Victim::Page(self.frame_page[frame] as usize),
            None if self.busy > 0 || self.any_leaving() => Victim::Wait,
            None => Victim::None,
        }
    }

    /// Whether some frame's page is locked, but no longer pinned: its mapping is being taken away, and the
    /// frame is free once it's gone.
    fn any_leaving(&self) -> bool {
        let pages = self.frame_page[..self.frames.len()]
            .iter()
            .filter(|page| **page != NO_PAGE);
        pages
            .map(|page| &self.pages[*page as usize])
            .any(|p| p.pins == 0 && p.slot == NO_SLOT)
    }

    /// A resident, unpinned page has just gone from the page tables, and `track` is what its entry
    /// said when it went. Anything not written since the store's copy, or since it was fresh, is
    /// just dropped.
    pub fn evict(&mut self, page: usize, track: Track) -> Evicted {
        let p = &mut self.pages[page];
        assert_eq!(p.state, State::Resident, "evicting what's not resident");
        assert_eq!(p.pins, 0, "evicting what's pinned");
        assert_ne!(p.slot, NO_SLOT, "evicting what has nowhere to go");
        let frame = p.frame as usize;
        self.policy.removed(frame);
        if track.dirty || p.slot & SLOT_CHANGED != 0 {
            p.state = State::PagingOut;
            p.slot &= !SLOT_CHANGED;
            self.busy += 1;
            return Evicted::Write {
                frame,
                slot: p.slot as usize,
            };
        }
        p.state = if p.stored { State::Stored } else { State::Fresh };
        self.stats.clean_evictions += 1;
        self.frame_page[frame] = NO_PAGE;
        self.frames.release(frame);
        Evicted::Done
    }

    /// The write from [`Evicted::Write`] finished, so the frame's free.
    pub fn written(&mut self, page: usize) {
        let p = &mut self.pages[page];
        assert_eq!(p.state, State::PagingOut);
        p.state = State::Stored;
        p.stored = true;
        self.busy -= 1;
        self.stats.dirty_evictions += 1;
        let frame = p.frame as usize;
        self.frame_page[frame] = NO_PAGE;
        self.frames.release(frame);
    }

    /// Whether a page could be evicted right now.
    pub fn evictable(&self, page: usize) -> bool {
        self.pages[page].evictable()
    }

    /// Takes a pin on a resident page. Each page pinned leaves one less frame for everything else,
    /// and at least one has to be left, or nothing else could ever run.
    pub fn pin(&mut self, page: usize) -> Result<(), PageError> {
        let p = &mut self.pages[page];
        assert_eq!(p.state, State::Resident, "only a resident page can be pinned");
        if p.pins == u16::MAX {
            return Err(PageError::Pinned);
        }
        if p.pins == 0 {
            if self.pinned + 1 >= self.frames.len() {
                return Err(PageError::Pinned);
            }
            self.pinned += 1;
        }
        p.pins += 1;
        Ok(())
    }

    pub fn unpin(&mut self, page: usize) {
        let p = &mut self.pages[page];
        assert!(p.pins > 0, "unpinning what's not pinned");
        p.pins -= 1;
        if p.pins == 0 {
            self.pinned -= 1;
        }
    }

    /// Says whether a page can be taken away now. It can't be while it's pinned; while it's busy
    /// the answer is to wait. If `Ok(true)`, it's resident and the caller takes its entry away, then
    /// [`Pager::unmap`].
    pub fn check_unmap(&self, page: usize) -> Result<Option<bool>, PageError> {
        let p = &self.pages[page];
        match p.state {
            State::Unmapped => Err(PageError::NotMapped),
            _ if p.pins > 0 => Err(PageError::Pinned),
            _ if p.busy() => Ok(None),
            State::Resident => Ok(Some(true)),
            _ => Ok(Some(false)),
        }
    }

    /// Takes a page away for good, once its entry has gone.
    pub fn unmap(&mut self, page: usize) {
        let p = self.pages[page];
        assert!(!p.busy() && p.pins == 0, "taking away a page still in use");
        if p.state == State::Resident {
            let frame = p.frame as usize;
            self.policy.removed(frame);
            self.frame_page[frame] = NO_PAGE;
            self.frames.release(frame);
        }
        if p.slot != NO_SLOT {
            self.slots.release((p.slot & !SLOT_CHANGED) as usize);
        }
        self.pages[page] = Page::UNMAPPED;
    }

    /// For checking: every frame's page says it has that frame, and the counts add up.
    pub fn check(&self) -> Result<(), &'static str> {
        let mut used = 0;
        let mut pinned = 0;
        let mut busy = 0;
        for (index, p) in self.pages.iter().enumerate() {
            if p.pins > 0 {
                pinned += 1;
            }
            if p.busy() {
                busy += 1;
            }
            if matches!(p.state, State::Resident | State::PagingIn | State::PagingOut) {
                used += 1;
                if self.frame_page[p.frame as usize] != index as u32 {
                    return Err("a page's frame is someone else's");
                }
            }
            if p.pins > 0 && p.state != State::Resident {
                return Err("a pinned page isn't resident");
            }
        }
        if used + self.frames.free_count() != self.frames.len() {
            return Err("frames gone missing");
        }
        if pinned != self.pinned {
            return Err("pin count is wrong");
        }
        if busy != self.busy {
            return Err("busy count is wrong");
        }
        Ok(())
    }
}

/// What a policy sees: only pages that could go are candidates.
struct View<'a, H> {
    pages: &'a [Page],
    frame_page: &'a [u32],
    frames: usize,
    hardware: &'a mut H,
}

impl<H: PageHardware> View<'_, H> {
    fn page_of(&self, frame: usize) -> Option<usize> {
        let page = self.frame_page[frame];
        (page != NO_PAGE)
            .then_some(page as usize)
            .filter(|page| self.pages[*page].evictable())
    }
}

impl<H: PageHardware> FrameView for View<'_, H> {
    fn frames(&self) -> usize {
        self.frames
    }

    fn candidate(&mut self, frame: usize) -> Option<Track> {
        let index = self.page_of(frame)?;
        Some(self.hardware.track(index, &self.pages[index]))
    }

    fn clear_accessed(&mut self, frame: usize) {
        let index = self.page_of(frame).expect("only a candidate's bits are cleared");
        self.hardware.clear_accessed(index, &self.pages[index]);
    }
}

#[cfg(test)]
mod tests;
