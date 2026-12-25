//! Faults that found nothing to do: the page is in memory, and its entry already allows the access.
//!
//! Most of the time that's a TLB behind its entry. An entry made to allow more, or to say more, is told
//! to no other CPU, as one that remembers the old entry only faults; a CPU may also remember that
//! nothing was there. The cure is to have that CPU's TLB forget the page and let the access go again.
//! But the hardware can have reasons of its own that no entry shows, and then the access would fault
//! for ever: so a fault is only let go again if it could have been the TLB's doing.
//!
//! TLBs are each CPU's own, and so is what's remembered here. A thread can fault on one CPU and be on
//! another by the time the fault's dealt with, as that happens with interrupts on; and it can go from
//! one CPU with an old entry to another with one as old. Neither is the hardware's refusal. What is: a
//! CPU that was made to forget the page, for this thread at this address, with no entry changed since
//! and no other such fault dealt with on that CPU, taking the same fault again.

/// What each CPU last forgot a page for.
pub struct Spurious<const CPUS: usize> {
    /// The thread and address of the last fault for which this CPU's TLB was made to forget a page
    /// whose entry was fine, if no entry has changed since.
    last: [Option<(usize, usize)>; CPUS],
}

impl<const CPUS: usize> Default for Spurious<CPUS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const CPUS: usize> Spurious<CPUS> {
    pub const fn new() -> Self {
        Self { last: [None; CPUS] }
    }

    /// A fault by `thread` at `address`, taken on the CPU `taken_on`, found the entry fine, and the
    /// CPU it's being dealt with on, `forgot`, has just had its TLB forget the page: both under one
    /// hold of the lock that entries change under. True if the access is worth another try.
    pub fn already_fine(&mut self, taken_on: usize, forgot: usize, thread: usize, address: usize) -> bool {
        if self.last[taken_on] == Some((thread, address)) {
            // That CPU walked the tables for this since the entry last changed, and it wasn't enough.
            self.last[taken_on] = None;
            return false;
        }
        self.last[forgot] = Some((thread, address));
        true
    }

    /// Some entry now says something else, so any CPU may be behind again.
    pub fn entry_changed(&mut self) {
        self.last = [None; CPUS];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    const CPUS: usize = 4;
    const THREAD: usize = 7;
    const ADDRESS: usize = 0x8000_1000;

    #[test]
    fn a_thread_that_goes_from_one_cpu_behind_its_entry_to_another_is_let_go_both_times() {
        let mut spurious = Spurious::<CPUS>::new();
        // Its entry was made to allow a write, on CPU 0, and CPUs 1 and 2 remember it read-only.
        spurious.entry_changed();
        assert!(spurious.already_fine(1, 1, THREAD, ADDRESS));
        // Moved before it got to try again, to a CPU as far behind.
        assert!(
            spurious.already_fine(2, 2, THREAD, ADDRESS),
            "another CPU's TLB, not the hardware"
        );
        // And each of those, having forgotten, has no excuse left.
        assert!(!spurious.already_fine(2, 2, THREAD, ADDRESS));
        assert!(!spurious.already_fine(1, 1, THREAD, ADDRESS));
    }

    #[test]
    fn a_fault_dealt_with_on_another_cpu_leaves_the_one_it_was_taken_on_its_try() {
        let mut spurious = Spurious::<CPUS>::new();
        // Taken on CPU 1, and the thread was on CPU 3 by the time anything looked: CPU 3 forgot.
        assert!(spurious.already_fine(1, 3, THREAD, ADDRESS));
        // Back on CPU 1, which still has what it had.
        assert!(
            spurious.already_fine(1, 1, THREAD, ADDRESS),
            "CPU 1 never forgot anything"
        );
        assert!(!spurious.already_fine(1, 1, THREAD, ADDRESS));
        // CPU 3 did forget, for this, and faults all the same.
        assert!(!spurious.already_fine(3, 3, THREAD, ADDRESS));
    }

    #[test]
    fn a_change_to_any_entry_gives_every_cpu_another_try() {
        let mut spurious = Spurious::<CPUS>::new();
        assert!(spurious.already_fine(0, 0, THREAD, ADDRESS));
        assert!(spurious.already_fine(1, 1, THREAD, ADDRESS));
        spurious.entry_changed();
        assert!(spurious.already_fine(0, 0, THREAD, ADDRESS));
        assert!(spurious.already_fine(1, 1, THREAD, ADDRESS));
    }

    #[test]
    fn the_same_fault_twice_on_one_cpu_is_the_hardwares_own_refusal_once() {
        let mut spurious = Spurious::<CPUS>::new();
        assert!(spurious.already_fine(2, 2, THREAD, ADDRESS));
        assert!(!spurious.already_fine(2, 2, THREAD, ADDRESS));
        // Said once: whatever comes of that, the next is looked at afresh.
        assert!(spurious.already_fine(2, 2, THREAD, ADDRESS));
        // Another thread's, or another address, is another fault.
        assert!(spurious.already_fine(2, 2, THREAD + 1, ADDRESS));
        assert!(spurious.already_fine(2, 2, THREAD + 1, ADDRESS + 4096));
        assert!(!spurious.already_fine(2, 2, THREAD + 1, ADDRESS + 4096));
    }

    /// One page's entry, as how much it allows, and what each CPU's TLB has of it.
    struct Machine {
        entry: u32,
        tlbs: [Option<u32>; CPUS],
    }

    /// Threads that move between CPUs whenever they could, over entries that only ever allow more
    /// without anyone being told, or less with everyone told: every fault that finds its entry fine
    /// is then a TLB's doing, and none may be taken for anything else, wherever the thread's been.
    #[test]
    fn no_fault_a_tlb_caused_is_ever_refused_wherever_its_thread_goes() {
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let mut spurious = Spurious::<CPUS>::new();
            const PAGES: usize = 3;
            let mut pages: [Machine; PAGES] = core::array::from_fn(|_| Machine {
                entry: 0,
                tlbs: [None; CPUS],
            });
            // Where each thread is, and what it's in the middle of: a page and how much it needs.
            let mut on = [0usize; 3];
            let mut doing: [Option<(usize, u32)>; 3] = [None; 3];
            for _ in 0..4000 {
                let thread = rng.pick(3);
                let (page, need) = *doing[thread].get_or_insert_with(|| (rng.pick(PAGES), rng.below(3) as u32));
                let machine = &mut pages[page];
                let cpu = on[thread];
                let remembered = *machine.tlbs[cpu].get_or_insert(machine.entry);
                if remembered >= need {
                    // The access went through. Now and then, the page is made to allow less.
                    doing[thread] = None;
                    if rng.below(8) == 0 {
                        machine.entry = rng.below(u64::from(machine.entry) + 1) as u32;
                        machine.tlbs = [None; CPUS];
                        spurious.entry_changed();
                    }
                    continue;
                }
                // A fault, taken here. With interrupts on, the thread may be elsewhere before the lock.
                let taken_on = cpu;
                if rng.below(2) == 0 {
                    on[thread] = rng.pick(CPUS);
                }
                let now_on = on[thread];
                if machine.entry < need {
                    machine.entry = need;
                    machine.tlbs[now_on] = None;
                    spurious.entry_changed();
                } else {
                    machine.tlbs[now_on] = None;
                    assert!(
                        spurious.already_fine(taken_on, now_on, thread, page),
                        "seed {seed}: thread {thread} refused, taken on {taken_on}, now on {now_on}"
                    );
                }
                // And it may move again before the access is tried again.
                if rng.below(2) == 0 {
                    on[thread] = rng.pick(CPUS);
                }
            }
        }
    }
}
