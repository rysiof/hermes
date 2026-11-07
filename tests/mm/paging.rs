//! Demand paging, from the kernel's own threads, on a store in RAM: more pages than frames, what happens
//! when threads get in each other's way, and the calls for managing it.
#![no_std]
#![no_main]

include!("paging_common.rs");

use core::sync::atomic::AtomicPtr;
use hermes::lock::KernelGuard;
use hermes::mm::paging::{self, page_in, page_out, pin, unpin};
use hermes::mm::{self, MapFlags, MmError};
use hermes::thread::{sleep, yield_now};

const FRAMES: usize = hermes_config::MM_FRAMES as usize;
/// Plenty more than there are frames.
const PAGES: usize = FRAMES * 4;
/// All these threads make calls deep into the kernel, on top of which page faults go to the store.
const THREAD_STACK: usize = 16 * 1024;

fn setup() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if !DONE.swap(true, SeqCst) {
        paging::set_store(ram_store(PAGES * 2));
    }
    HOLD_READS.store(false, SeqCst);
    HOLD_WRITES.store(false, SeqCst);
}

fn map(pages: usize) -> *mut u8 {
    setup();
    mm::map_anon(pages * PAGE, MapFlags::RW).unwrap()
}

fn unmap(memory: *mut u8, pages: usize) {
    // SAFETY: the test is done with it.
    unsafe { mm::unmap(memory, pages * PAGE) }.unwrap();
}

static SHARED: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static FINISHED: AtomicUsize = AtomicUsize::new(0);

fn shared() -> *mut u8 {
    SHARED.load(SeqCst)
}

/// Each thread has a part of the mapping of its own, and goes at it at random.
const RACERS: usize = 3;
const RACER_PAGES: usize = PAGES / RACERS;

fn racer(index: usize) {
    let base = shared().wrapping_add(index * RACER_PAGES * PAGE);
    let seed = 0x1111_1111 * (index as u32 + 1);
    let mut counts = [0u8; RACER_PAGES];
    let mut rand = Rand(0x1234 + index as u32);
    fill(base, RACER_PAGES, seed);
    for round in 0..4000 {
        let page = rand.below(RACER_PAGES);
        let at = rand.below(WORDS);
        let address = base.wrapping_add(page * PAGE).cast::<u32>().wrapping_add(at);
        if rand.below(2) == 0 {
            // SAFETY: part of the mapping, and only this thread's.
            let got = unsafe { address.read_volatile() };
            assert_eq!(
                got,
                word(seed, page, at) ^ (counts[page] as u32) * 7,
                "racer {index} {round}"
            );
        } else {
            // Every word of a page has to stay the same as the others, so all of them change.
            counts[page] = counts[page].wrapping_add(1);
            for at in 0..WORDS {
                let value = word(seed, page, at) ^ (counts[page] as u32) * 7;
                // SAFETY: as above.
                unsafe {
                    base.wrapping_add(page * PAGE)
                        .cast::<u32>()
                        .wrapping_add(at)
                        .write_volatile(value)
                };
            }
        }
        if round % 256 == 0 {
            yield_now();
        }
    }
    for page in 0..RACER_PAGES {
        for at in 0..WORDS {
            // SAFETY: as above.
            let got = unsafe {
                base.wrapping_add(page * PAGE)
                    .cast::<u32>()
                    .wrapping_add(at)
                    .read_volatile()
            };
            assert_eq!(got, word(seed, page, at) ^ (counts[page] as u32) * 7);
        }
    }
    FINISHED.fetch_add(1, SeqCst);
}

fn racer_0() {
    racer(0);
}
fn racer_1() {
    racer(1);
}
fn racer_2() {
    racer(2);
}

hermes::thread!(RACER_0, stack = THREAD_STACK, priority = 10, racer_0);
hermes::thread!(RACER_1, stack = THREAD_STACK, priority = 10, racer_1);
hermes::thread!(RACER_2, stack = THREAD_STACK, priority = 10, racer_2);

fn faults_on_shared_page() {
    // SAFETY: mapped by the test that started this.
    let got = unsafe { shared().cast::<u32>().read_volatile() };
    assert_eq!(got, word(7, 0, 0));
    FINISHED.fetch_add(1, SeqCst);
}

hermes::thread!(READER_A, stack = THREAD_STACK, priority = 8, faults_on_shared_page);
hermes::thread!(READER_B, stack = THREAD_STACK, priority = 8, faults_on_shared_page);

fn writes_shared_page() {
    fill_page(shared(), 0, 99);
    FINISHED.fetch_add(1, SeqCst);
}

hermes::thread!(WRITER, stack = THREAD_STACK, priority = 8, writes_shared_page);

fn pages_out_shared() {
    page_out(shared(), PAGE).unwrap();
    FINISHED.fetch_add(1, SeqCst);
}

hermes::thread!(PAGER, stack = THREAD_STACK, priority = 8, pages_out_shared);

hermes::ktest! {
    fn more_pages_than_frames_keep_what_they_hold() {
        let before = paging::stats();
        let memory = map(PAGES);
        fill(memory, PAGES, 0xdead_beef);
        check(memory, PAGES, 0xdead_beef);
        let mut rand = Rand(0x5555);
        for _ in 0..PAGES * 8 {
            check_page(memory, rand.below(PAGES), 0xdead_beef);
        }
        let after = paging::stats();
        assert!(after.evictions() - before.evictions() >= (PAGES - FRAMES) as u64, "{after:?}");
        assert!(after.dirty_evictions - before.dirty_evictions >= (PAGES - FRAMES) as u64);
        assert!(after.page_ins - before.page_ins >= (PAGES - FRAMES) as u64);
        assert_eq!(after.zero_fills - before.zero_fills, PAGES as u64);
        unmap(memory, PAGES);
        assert_eq!(mm::free_frames(), FRAMES, "all frames come back");
    }

    fn a_fresh_page_reads_as_zeros_every_time() {
        let memory = map(PAGES);
        for page in 0..PAGES {
            // SAFETY: just mapped.
            let word = unsafe { memory.add(page * PAGE + 8).cast::<u32>().read_volatile() };
            assert_eq!(word, 0);
        }
        // None of those has been written, so going needs no writes, and they read as nothing again.
        let writes = WRITES.load(SeqCst);
        for page in 0..PAGES {
            // SAFETY: as above.
            assert_eq!(unsafe { memory.add(page * PAGE).read_volatile() }, 0);
        }
        assert_eq!(WRITES.load(SeqCst), writes);
        unmap(memory, PAGES);
    }

    fn a_clean_page_goes_without_a_write_and_a_dirty_one_with_one() {
        let memory = map(2);
        fill(memory, 2, 3);
        page_out(memory, 2 * PAGE).unwrap();
        check(memory, 2, 3);
        let before = paging::stats();
        let writes = WRITES.load(SeqCst);
        // Read since it came back, and not written.
        page_out(memory, 2 * PAGE).unwrap();
        assert_eq!(WRITES.load(SeqCst), writes);
        assert_eq!(paging::stats().clean_evictions - before.clean_evictions, 2);
        check_page(memory, 0, 3);
        fill_page(memory, 0, 4);
        page_out(memory, 2 * PAGE).unwrap();
        assert_eq!(WRITES.load(SeqCst), writes + 1, "just the page that was written");
        check_page(memory, 0, 4);
        check_page(memory, 1, 3);
        unmap(memory, 2);
    }

    fn a_page_out_really_takes_the_mapping_away() {
        let memory = map(1);
        fill(memory, 1, 21);
        // In the TLB for certain now, by being written and read just before.
        check(memory, 1, 21);
        let before = paging::stats();
        page_out(memory, PAGE).unwrap();
        // SAFETY: mapped.
        let _ = unsafe { memory.cast::<u32>().read_volatile() };
        assert_eq!(paging::stats().faults - before.faults, 1, "a stale TLB entry would have gone on working");
        assert_eq!(paging::stats().page_ins - before.page_ins, 1);
        // A write after that one has to count as one too, however that's found out.
        let writes = WRITES.load(SeqCst);
        // SAFETY: mapped.
        unsafe { memory.cast::<u32>().add(1).write_volatile(77) };
        page_out(memory, PAGE).unwrap();
        assert_eq!(WRITES.load(SeqCst), writes + 1, "that write was noticed");
        // SAFETY: mapped.
        assert_eq!(unsafe { memory.cast::<u32>().add(1).read_volatile() }, 77);
        unmap(memory, 1);
    }

    fn a_page_in_means_no_fault_after_it() {
        let memory = map(4);
        fill(memory, 4, 8);
        page_out(memory, 4 * PAGE).unwrap();
        page_in(memory, 4 * PAGE).unwrap();
        let before = paging::stats();
        for page in 0..4 {
            // SAFETY: mapped.
            let _ = unsafe { memory.add(page * PAGE).read_volatile() };
        }
        assert_eq!(paging::stats().faults, before.faults);
        check(memory, 4, 8);
        unmap(memory, 4);
    }

    fn a_pinned_page_stays_whatever_else_comes_and_goes() {
        let memory = map(PAGES);
        fill_page(memory, 0, 5);
        pin(memory, PAGE).unwrap();
        assert_eq!(page_out(memory, PAGE), Err(MmError::Pinned));
        // SAFETY: nothing touches it after being refused, it stays as it is.
        assert_eq!(unsafe { mm::unmap(memory, PAGES * PAGE) }, Err(MmError::Pinned));
        for page in 1..PAGES {
            fill_page(memory, page, 5);
        }
        let before = paging::stats();
        // No fault on it, and with interrupts masked that would be the end of everything.
        {
            let _guard = KernelGuard::lock();
            check_page(memory, 0, 5);
            // A pinned page can be written with them masked too.
            fill_page(memory, 0, 6);
        }
        assert_eq!(paging::stats().faults, before.faults);
        unpin(memory, PAGE).unwrap();
        assert_eq!(unpin(memory, PAGE), Err(MmError::NotMapped));
        page_out(memory, PAGE).unwrap();
        check_page(memory, 0, 6);
        unmap(memory, PAGES);
    }

    fn the_last_frame_cannot_be_pinned() {
        let memory = map(FRAMES);
        assert_eq!(pin(memory, FRAMES * PAGE), Err(MmError::Pinned));
        // Nothing stayed pinned of what got that far.
        page_out(memory, FRAMES * PAGE).unwrap();
        pin(memory, (FRAMES - 1) * PAGE).unwrap();
        // Everything's pinned but one, which has to do for everything else.
        let other = mm::map_anon(4 * PAGE, MapFlags::RW).unwrap();
        fill(other, 4, 31);
        check(other, 4, 31);
        unmap(other, 4);
        unpin(memory, (FRAMES - 1) * PAGE).unwrap();
        unmap(memory, FRAMES);
    }

    fn a_locked_mapping_is_there_from_the_start_and_stays() {
        setup();
        let free = mm::free_frames();
        let memory = mm::map_anon(2 * PAGE, MapFlags::RW.union(MapFlags::LOCK)).unwrap();
        assert_eq!(mm::free_frames(), free.saturating_sub(2).min(FRAMES - 2));
        assert_eq!(page_out(memory, 2 * PAGE), Err(MmError::Pinned));
        {
            let _guard = KernelGuard::lock();
            fill(memory, 2, 41);
            check(memory, 2, 41);
        }
        unmap(memory, 2);
    }

    fn what_was_written_before_it_was_made_read_only_is_not_lost() {
        let memory = map(1);
        fill(memory, 1, 51);
        // SAFETY: nobody writes to it after this.
        unsafe { mm::protect(memory, PAGE, MapFlags::READ) }.unwrap();
        page_out(memory, PAGE).unwrap();
        check(memory, 1, 51);
        // SAFETY: nobody's using it.
        unsafe { mm::protect(memory, PAGE, MapFlags::RW) }.unwrap();
        fill(memory, 1, 52);
        page_out(memory, PAGE).unwrap();
        check(memory, 1, 52);
        unmap(memory, 1);
    }

    fn code_comes_back_as_code() {
        #[cfg(target_arch = "aarch64")]
        const CODE: &[u8] = &[0x40, 0x05, 0x80, 0x52, 0xc0, 0x03, 0x5f, 0xd6]; // mov w0, #42; ret
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        const CODE: &[u8] = &[0xb8, 42, 0, 0, 0, 0xc3]; // mov eax, 42; ret
        #[cfg(target_arch = "arm")]
        const CODE: &[u8] = &[0x2a, 0x00, 0xa0, 0xe3, 0x1e, 0xff, 0x2f, 0xe1]; // mov r0, #42; bx lr
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        const CODE: &[u8] = &[0x13, 0x05, 0xa0, 0x02, 0x67, 0x80, 0x00, 0x00]; // li a0, 42; ret
        #[cfg(target_arch = "xtensa")]
        const CODE: &[u8] = &[0x22, 0xa0, 0x2a, 0x80, 0x00, 0x00]; // movi a2, 42; ret
        let memory = map(1);
        // SAFETY: just mapped, for this.
        unsafe { core::ptr::copy_nonoverlapping(CODE.as_ptr(), memory, CODE.len()) };
        // SAFETY: what's there is code.
        unsafe { mm::protect(memory, PAGE, MapFlags::X) }.unwrap();
        page_out(memory, PAGE).unwrap();
        let before = paging::stats();
        // SAFETY: as above.
        let run: extern "C" fn() -> u32 = unsafe { core::mem::transmute(memory) };
        assert_eq!(run(), 42);
        assert_eq!(paging::stats().faults - before.faults, 1, "running it brought it in");
        unmap(memory, 1);
    }

    fn threads_going_at_it_together_keep_their_contents() {
        let memory = map(PAGES);
        SHARED.store(memory, SeqCst);
        FINISHED.store(0, SeqCst);
        let before = paging::stats();
        RACER_0.start();
        RACER_1.start();
        RACER_2.start();
        RACER_0.join();
        RACER_1.join();
        RACER_2.join();
        assert_eq!(FINISHED.load(SeqCst), 3);
        let after = paging::stats();
        assert!(after.evictions() - before.evictions() > PAGES as u64, "{after:?}");
        unmap(memory, PAGES);
        assert_eq!(mm::free_frames(), FRAMES);
    }

    fn a_second_thread_waits_for_a_page_on_its_way_in() {
        let memory = map(1);
        fill(memory, 1, 7);
        page_out(memory, PAGE).unwrap();
        SHARED.store(memory, SeqCst);
        FINISHED.store(0, SeqCst);
        HOLD_READS.store(true, SeqCst);
        let before = paging::stats();
        let reads = READS.load(SeqCst);
        READER_A.start();
        // That thread is now in the store, blocked, with the page on its way.
        ARRIVED.take(Timeout::Forever).unwrap();
        READER_B.start();
        while paging::stats().busy_waits == before.busy_waits {
            sleep(1);
        }
        // Reading it again now from here would wait as well, so nothing's done until it's let go.
        assert_eq!(FINISHED.load(SeqCst), 0);
        HOLD_READS.store(false, SeqCst);
        LEAVE.give();
        READER_A.join();
        READER_B.join();
        assert_eq!(FINISHED.load(SeqCst), 2);
        assert_eq!(READS.load(SeqCst), reads + 1, "one read did for both of them");
        unmap(memory, 1);
    }

    fn a_write_during_a_write_out_is_not_lost() {
        let memory = map(1);
        fill(memory, 1, 7);
        SHARED.store(memory, SeqCst);
        FINISHED.store(0, SeqCst);
        HOLD_WRITES.store(true, SeqCst);
        let before = paging::stats();
        PAGER.start();
        // It's in the store, blocked, with the page's mapping gone and what it held on its way.
        ARRIVED.take(Timeout::Forever).unwrap();
        WRITER.start();
        while paging::stats().busy_waits == before.busy_waits {
            sleep(1);
        }
        assert_eq!(FINISHED.load(SeqCst), 0, "the write has to wait");
        HOLD_WRITES.store(false, SeqCst);
        LEAVE.give();
        PAGER.join();
        WRITER.join();
        check_page(memory, 0, 99);
        // And it goes out in its turn, with the new contents, proving nothing kept the old.
        page_out(memory, PAGE).unwrap();
        check_page(memory, 0, 99);
        unmap(memory, 1);
    }

    fn a_mapping_cannot_be_taken_away_from_under_a_busy_page() {
        let memory = map(1);
        fill(memory, 1, 7);
        SHARED.store(memory, SeqCst);
        FINISHED.store(0, SeqCst);
        HOLD_WRITES.store(true, SeqCst);
        PAGER.start();
        ARRIVED.take(Timeout::Forever).unwrap();
        // Waits for that to finish, for which this has to give up the CPU to something that'll let it.
        HOLD_WRITES.store(false, SeqCst);
        LEAVE.give();
        unmap(memory, 1);
        PAGER.join();
        assert_eq!(mm::free_frames(), FRAMES);
    }

    fn counts_are_kept_for_each_thread_too() {
        #[cfg(CONFIG_DEMAND_PAGING_THREAD_STATS)]
        {
            let me = hermes::thread::current().index();
            let memory = map(4);
            let before = paging::thread_stats(me);
            fill(memory, 4, 71);
            let after = paging::thread_stats(me);
            assert_eq!(after.faults - before.faults, 4);
            assert_eq!(after.zero_fills - before.zero_fills, 4);
            page_out(memory, 4 * PAGE).unwrap();
            assert_eq!(paging::thread_stats(me).dirty_evictions - after.dirty_evictions, 4);
            unmap(memory, 4);
        }
    }

    fn page_tables_are_not_in_anything_that_gets_evicted() {
        let memory = map(PAGES);
        fill(memory, PAGES, 61);
        let frames = mm::free_frames();
        // Every frame in use is a page of this mapping's, so there's no room for any tables in there,
        // which could only come from what's here in frames if they counted. They'd also have gone out.
        assert_eq!(frames, 0);
        check(memory, PAGES, 61);
        unmap(memory, PAGES);
        assert_eq!(mm::free_frames(), FRAMES);
    }
}

hermes::ktest_main!("paging");
