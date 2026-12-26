//! As `shootdowns.rs`, with demand paging, which leaves it to a fault to find out that an entry's changed, except for what
//! mustn't fault: pages that are pinned, or mapped to stay.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::mm::paging::{RamStore, pin, set_store, unpin};
use hermes::mm::{self, MapFlags};

include!("shootdowns_common.rs");

extern crate alloc;

const PAGES: usize = 3;

/// A mapping that paging may take from memory, though there's no reason to here.
fn map() -> *mut u8 {
    static DONE: AtomicBool = AtomicBool::new(false);
    if !DONE.swap(true, SeqCst) {
        set_store(RamStore::new(alloc::vec![0; 8 * PAGE]));
    }
    mm::map_anon(PAGES * PAGE, MapFlags::RW).unwrap()
}

fn unmap(memory: *mut u8) {
    // SAFETY: the test is done with it.
    unsafe { mm::unmap(memory, PAGES * PAGE) }.unwrap();
}

hermes::ktest! {
    fn what_can_fault_is_told_nobody() {
        let (memory, asked) = asked_during(|| {
            let memory = map();
            for page in 0..PAGES {
                // SAFETY: just mapped, and only this test's.
                unsafe { memory.add(page * PAGE).write_volatile(1) };
            }
            memory
        });
        assert_eq!(asked, 0);
        unmap(memory);
    }

    fn what_is_mapped_to_stay_is_told_once_where_a_tlb_may_remember_there_was_none() {
        let flags = MapFlags::RW.union(MapFlags::LOCK);
        let (memory, asked) = asked_during(|| mm::map_anon(PAGES * PAGE, flags).unwrap());
        assert_eq!(asked, FOR_A_NEW_MAPPING);
        unmap(memory);
        let ((stack, size), asked) = asked_during(|| mm::map_stack(PAGES * PAGE).unwrap());
        assert_eq!((size, asked), (PAGES * PAGE, FOR_A_NEW_MAPPING));
        unmap(stack);
    }

    fn what_is_pinned_is_told_once_whoever_brought_it_in() {
        let memory = map();
        // Read, so there's an entry that doesn't say it's been written to, and one page that isn't there at all.
        for page in 0..PAGES - 1 {
            // SAFETY: just mapped, and only this test's.
            assert_eq!(unsafe { memory.add(page * PAGE).read_volatile() }, 0);
        }
        // The second time there's nothing to change, and another CPU can still have what was there before the first.
        for time in 0..2 {
            let ((), asked) = asked_during(|| pin(memory, PAGES * PAGE).unwrap());
            assert_eq!(asked, 1, "time {time}");
        }
        let ((), asked) = asked_during(|| (0..2).for_each(|_| unpin(memory, PAGES * PAGE).unwrap()));
        assert_eq!(asked, 0);
        unmap(memory);
    }
}

hermes::ktest_main!("mm_shootdowns_paging");
