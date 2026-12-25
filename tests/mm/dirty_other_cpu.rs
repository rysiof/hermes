//! That a page was written is noted, on some hardware, by the MMU of the CPU that wrote it, in the page's
//! entry, at any moment: this one has another CPU's MMU do that just as this CPU takes the entry away, or
//! changes it. An entry read and then written, rather than swapped, loses the note whenever it lands
//! between the two, and the write with it, as a page that says it's not been written isn't written out. See
//! §7.80 of the design. Where writes are noted by faults instead there's nothing to lose, and this passes
//! for that reason.
#![no_std]
#![no_main]

include!("paging_common.rs");

use core::sync::atomic::AtomicPtr;
use hermes::mm::paging::{self, page_out};
use hermes::mm::{self, MapFlags};
use hermes::smp::{ALL_CPUS, cpu_bit, current_cpu};
use hermes::thread::{set_current_cpu_mask, sleep};

const PAGES: usize = 16;
/// The chance of any one write landing where it matters is a few in a thousand, there being an instruction or
/// two for it to land between, so there are a good many: what's lost once in a while is lost all the same.
const ROUNDS: usize = 1500;
/// How long the other CPU may hold back, in turns of a loop, which goes round so as to hit any moment there
/// is between the call and its end.
const DELAYS: usize = 96;

static MEMORY: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
/// How many pages this CPU has started on, over all the rounds, and how many the other's written.
static STARTED: AtomicUsize = AtomicUsize::new(0);
static WRITTEN: AtomicUsize = AtomicUsize::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static WHERE: AtomicUsize = AtomicUsize::new(usize::MAX);

fn until(what: &str, done: impl Fn() -> bool) {
    let mut spins = 0u64;
    let mut slept = 0;
    while !done() {
        spins += 1;
        if spins.is_multiple_of(1 << 16) {
            sleep(1);
            slept += 1;
            assert!(slept < 60_000, "waited too long for {what}");
        }
        core::hint::spin_loop();
    }
}

fn word_of(memory: *mut u8, page: usize) -> *mut usize {
    memory.wrapping_add(page * PAGE).cast()
}

/// Writes each page as this CPU is told that the other one's starting on it, or a little after.
fn writes_in_step() {
    WHERE.store(current_cpu(), SeqCst);
    let memory = MEMORY.load(SeqCst);
    let mut next = 0;
    loop {
        until("the next page", || STARTED.load(SeqCst) > next || STOP.load(SeqCst));
        if STOP.load(SeqCst) {
            return;
        }
        // Prime to the pages in a round, so that each page gets each delay in time.
        for _ in 0..next % (DELAYS + 1) {
            core::hint::spin_loop();
        }
        // SAFETY: mapped by the test until this has returned, and writable.
        unsafe { word_of(memory, next % PAGES).write_volatile(next) };
        next += 1;
        WRITTEN.store(next, SeqCst);
    }
}

hermes::thread!(WRITER, stack = 16 * 1024, priority = 10, writes_in_step);

/// Each round, has every page written on another CPU while `meanwhile` is done to it here, and then sends all of
/// them out, so that whatever is known of them by then is what's kept.
fn every_write_is_kept(what: &str, meanwhile: impl Fn(*mut u8)) {
    let memory = mm::map_anon(PAGES * PAGE, MapFlags::RW).unwrap();
    // In the store, all of them, so that a page that hasn't been written since is just dropped.
    for page in 0..PAGES {
        // SAFETY: just mapped.
        unsafe { word_of(memory, page).write_volatile(usize::MAX) };
    }
    page_out(memory, PAGES * PAGE).unwrap();
    MEMORY.store(memory, SeqCst);
    STARTED.store(0, SeqCst);
    WRITTEN.store(0, SeqCst);
    STOP.store(false, SeqCst);
    set_current_cpu_mask(cpu_bit(0));
    WRITER.set_cpu_mask(cpu_bit(1));
    for page in 0..PAGES {
        // SAFETY: mapped. Back in memory, and not written.
        assert_eq!(unsafe { word_of(memory, page).read_volatile() }, usize::MAX);
    }
    WRITER.start();
    for round in 0..ROUNDS {
        for page in 0..PAGES {
            let number = round * PAGES + page;
            STARTED.store(number + 1, SeqCst);
            meanwhile(memory.wrapping_add(page * PAGE));
            until("the other CPU's write", || WRITTEN.load(SeqCst) > number);
        }
        page_out(memory, PAGES * PAGE).unwrap();
        for page in 0..PAGES {
            // SAFETY: mapped, and the other thread is waiting. This has it in memory for the next round, not
            // written.
            let got = unsafe { word_of(memory, page).read_volatile() };
            assert_eq!(got, round * PAGES + page, "round {round}: a write lost, {what}");
        }
    }
    STOP.store(true, SeqCst);
    WRITER.join();
    assert_eq!(WHERE.load(SeqCst), 1, "on another CPU than this");
    set_current_cpu_mask(ALL_CPUS);
    // SAFETY: nothing uses it from here on.
    unsafe { mm::unmap(memory, PAGES * PAGE) }.unwrap();
}

hermes::ktest! {
    fn a_write_as_the_page_goes_out_is_kept() {
        paging::set_store(ram_store(PAGES * 2));
        every_write_is_kept("as its page went out", |page| page_out(page, PAGE).unwrap());
    }

    fn a_write_as_what_the_page_allows_changes_is_kept() {
        every_write_is_kept("as its entry was changed", |page| {
            // SAFETY: it allows what it did.
            unsafe { mm::protect(page, PAGE, MapFlags::RW) }.unwrap();
        });
    }
}

hermes::ktest_main!("dirty_other_cpu");
