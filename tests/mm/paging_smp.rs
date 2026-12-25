//! Demand paging with several CPUs, each really running at once: Zephyr's demand paging cases on every
//! CPU together, its SMP races (`test_smp_concurrent_fault_race`, `test_smp_page_out_race`), and what
//! only several CPUs can get wrong: a frame given to another page while a CPU that wasn't told can still
//! write to it. See §7.80 of the design.
#![no_std]
#![no_main]

include!("paging_common.rs");

use core::sync::atomic::{AtomicPtr, AtomicU32};
use hermes::mm::paging::{self, page_in, page_out};
use hermes::mm::{self, MapFlags};
use hermes::smp::{ALL_CPUS, cpu_bit, current_cpu, online_cpus};
use hermes::thread::{set_current_cpu_mask, sleep};

const FRAMES: usize = hermes_config::MM_FRAMES as usize;
const CPUS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;
/// Each CPU's thread has as many pages as there are frames for all of them.
const EACH: usize = FRAMES;
const PAGES: usize = EACH * CPUS;
/// All these threads make calls deep into the kernel, on top of which page faults go to the store.
const THREAD_STACK: usize = 16 * 1024;
/// How long anything gets to happen, in ms: a lot, for a busy host.
const PATIENCE: u32 = 60_000;

fn setup() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if !DONE.swap(true, SeqCst) {
        paging::set_store(ram_store(PAGES * 2));
    }
    assert_eq!(online_cpus(), CPUS, "every CPU is up before any test");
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
/// Threads that have got to where they wait for each other, and the word that lets them go.
static READY: AtomicUsize = AtomicUsize::new(0);
static GO: AtomicUsize = AtomicUsize::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
/// How many are in the middle of it, and the most that ever were.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static MOST_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static FINISHED: AtomicUsize = AtomicUsize::new(0);
/// Which CPU each thread found itself on, by its number.
static WHERE: [AtomicUsize; 8] = [const { AtomicUsize::new(usize::MAX) }; 8];

fn shared() -> *mut u8 {
    SHARED.load(SeqCst)
}

fn reset() {
    READY.store(0, SeqCst);
    GO.store(0, SeqCst);
    STOP.store(false, SeqCst);
    ACTIVE.store(0, SeqCst);
    MOST_ACTIVE.store(0, SeqCst);
    FINISHED.store(0, SeqCst);
    for cpu in &WHERE {
        cpu.store(usize::MAX, SeqCst);
    }
}

/// Spins, as a thread with a CPU to itself may, until `done`, giving a slow host a moment now and then.
fn until(what: &str, done: impl Fn() -> bool) {
    let mut spins = 0u64;
    let mut slept = 0;
    while !done() {
        spins += 1;
        if spins.is_multiple_of(1 << 16) {
            sleep(1);
            slept += 1;
            assert!(slept < PATIENCE, "waited too long for {what}");
        }
        core::hint::spin_loop();
    }
}

/// Says it's there, and waits for everyone else to be.
fn arrive(index: usize) {
    WHERE[index].store(current_cpu(), SeqCst);
    READY.fetch_add(1, SeqCst);
    until("the word to go", || GO.load(SeqCst) != 0);
}

fn enter() {
    let now = ACTIVE.fetch_add(1, SeqCst) + 1;
    MOST_ACTIVE.fetch_max(now, SeqCst);
}

fn leave() {
    ACTIVE.fetch_sub(1, SeqCst);
}

fn word_at(memory: *mut u8, page: usize, at: usize) -> *mut u32 {
    memory.wrapping_add(page * PAGE).cast::<u32>().wrapping_add(at)
}

/// What Zephyr's `test_touch_anon_pages` and its two zigzags do, on a CPU's own part of a mapping far
/// bigger than memory, and then accesses at random, with every other CPU doing the same.
fn pager(index: usize) {
    let base = shared().wrapping_add(index * EACH * PAGE);
    let seed = 0x0101_0101 * (index as u32 + 1);
    arrive(index);
    enter();
    // Being let go together isn't yet being here together: a busy host can run one CPU to the end of all this
    // before another has woken.
    until("everyone to be in the middle of it", || {
        MOST_ACTIVE.load(SeqCst) == CPUS
    });
    fill(base, EACH, seed);
    check(base, EACH, seed);
    // From both ends towards the middle, and from the middle out.
    for page in 0..EACH / 2 {
        check_page(base, page, seed);
        check_page(base, EACH - 1 - page, seed);
    }
    for page in (0..EACH / 2).rev() {
        check_page(base, page, seed);
        check_page(base, EACH - 1 - page, seed);
    }
    let mut counts = [0u8; EACH];
    let mut rand = Rand(0x4321 + index as u32);
    for round in 0..1500 {
        let page = rand.below(EACH);
        let at = rand.below(WORDS);
        if rand.below(2) == 0 {
            // SAFETY: part of the mapping, and only this thread's.
            let got = unsafe { word_at(base, page, at).read_volatile() };
            assert_eq!(
                got,
                word(seed, page, at) ^ (counts[page] as u32) * 7,
                "pager {index} round {round}"
            );
        } else {
            // Every word of a page has to stay the same as the others, so all of them change.
            counts[page] = counts[page].wrapping_add(1);
            for at in 0..WORDS {
                let value = word(seed, page, at) ^ (counts[page] as u32) * 7;
                // SAFETY: as above.
                unsafe { word_at(base, page, at).write_volatile(value) };
            }
        }
    }
    for page in 0..EACH {
        for at in 0..WORDS {
            // SAFETY: as above.
            let got = unsafe { word_at(base, page, at).read_volatile() };
            assert_eq!(got, word(seed, page, at) ^ (counts[page] as u32) * 7);
        }
    }
    leave();
    FINISHED.fetch_add(1, SeqCst);
}

fn pager_0() {
    pager(0);
}
fn pager_1() {
    pager(1);
}
fn pager_2() {
    pager(2);
}
fn pager_3() {
    pager(3);
}

hermes::thread!(PAGER_0, stack = THREAD_STACK, priority = 10, pager_0);
hermes::thread!(PAGER_1, stack = THREAD_STACK, priority = 10, pager_1);
hermes::thread!(PAGER_2, stack = THREAD_STACK, priority = 10, pager_2);
hermes::thread!(PAGER_3, stack = THREAD_STACK, priority = 10, pager_3);

/// Zephyr's `smp_fault_ctx`: two threads let go at the same moment at one page.
static START: Semaphore = Semaphore::new(0, 2);
static AT_THE_GATE: Semaphore = Semaphore::new(0, 2);
static DONE: Semaphore = Semaphore::new(0, 2);
static MARKER: AtomicU32 = AtomicU32::new(0);
static READ: AtomicU32 = AtomicU32::new(0);
/// How many times either has got to where it's about to touch the page: two for each round.
static ABOUT_TO: AtomicUsize = AtomicUsize::new(0);

/// One round each time it's started, at the count `GO` reaches.
fn faulter(index: usize, access: impl Fn()) {
    WHERE[index].store(current_cpu(), SeqCst);
    let mut round = 1;
    loop {
        START.take(Timeout::Forever).unwrap();
        if STOP.load(SeqCst) {
            break;
        }
        AT_THE_GATE.give();
        until("the word to fault", || GO.load(SeqCst) >= round || STOP.load(SeqCst));
        if STOP.load(SeqCst) {
            break;
        }
        // Each sees the other here before going on, so nothing but the host can keep them apart. Whether they
        // then really overlap can't be asked for: a host with one CPU to spare runs one and then the other.
        ABOUT_TO.fetch_add(1, SeqCst);
        until("the other to be about to fault too", || {
            ABOUT_TO.load(SeqCst) >= round * 2
        });
        access();
        DONE.give();
        round += 1;
    }
}

fn writes_the_second_word() {
    faulter(0, || {
        // SAFETY: mapped by the test that started this.
        unsafe { word_at(shared(), 0, 1).write_volatile(MARKER.load(SeqCst)) };
    });
}

fn reads_the_first_word() {
    faulter(1, || {
        // SAFETY: as above.
        READ.store(unsafe { word_at(shared(), 0, 0).read_volatile() }, SeqCst);
    });
}

hermes::thread!(FAULT_WRITER, stack = THREAD_STACK, priority = 8, writes_the_second_word);
hermes::thread!(FAULT_READER, stack = THREAD_STACK, priority = 8, reads_the_first_word);

/// How far the thread below has counted, for whoever's watching.
static COUNTED: AtomicUsize = AtomicUsize::new(0);

/// Counts in the first word of the shared page, as fast as it can, with nothing between one write and
/// the next but the read that checks it. What it reads is always what it wrote last, wherever the page
/// has been meanwhile: a write that went to a frame the page had left, or one a page went out without,
/// shows up here as a count that went back.
fn counts_in_the_page() {
    let word = word_at(shared(), 0, 0);
    let mut count = 0u32;
    arrive(0);
    while !STOP.load(SeqCst) {
        // SAFETY: mapped by the test that started this.
        let got = unsafe { word.read_volatile() };
        assert_eq!(got, count, "the count went back, or forward by itself");
        count += 1;
        // SAFETY: as above.
        unsafe { word.write_volatile(count) };
        COUNTED.store(count as usize, SeqCst);
    }
    FINISHED.fetch_add(1, SeqCst);
}

hermes::thread!(COUNTER, stack = THREAD_STACK, priority = 8, counts_in_the_page);

/// Which thread the one below is, for its counts of paging.
static READER: AtomicUsize = AtomicUsize::new(0);

/// Reads the first word of the shared page over and over, so the page is always just used.
fn reads_the_page() {
    let word = word_at(shared(), 0, 0);
    READER.store(hermes::thread::current().index(), SeqCst);
    arrive(0);
    while !STOP.load(SeqCst) {
        // SAFETY: mapped by the test that started this.
        assert_eq!(unsafe { word.read_volatile() }, 0x600d);
        COUNTED.fetch_add(1, SeqCst);
    }
    FINISHED.fetch_add(1, SeqCst);
}

hermes::thread!(BUSY_READER, stack = THREAD_STACK, priority = 8, reads_the_page);

/// Makes mappings, uses them and takes them away, while other CPUs are short of frames.
fn maps_and_unmaps() {
    arrive(0);
    let mut round = 0u32;
    while !STOP.load(SeqCst) {
        // By turns what can go to the store, and what's locked, which has no place there: as it's unmapped
        // there's a moment when it's no longer pinned, and it mustn't be anyone's choice then.
        let lock = if round % 2 == 1 { MapFlags::LOCK } else { MapFlags::RW };
        let memory = mm::map_anon(4 * PAGE, MapFlags::RW.union(lock)).unwrap();
        fill(memory, 4, 0x5eed_0000 + round);
        check(memory, 4, 0x5eed_0000 + round);
        unmap(memory, 4);
        round += 1;
        COUNTED.store(round as usize, SeqCst);
    }
    FINISHED.fetch_add(1, SeqCst);
}

hermes::thread!(MAPPER, stack = THREAD_STACK, priority = 8, maps_and_unmaps);

/// The rest of the frames' worth, written and read back over and over: any of its frames could be one
/// another page just left.
fn fills_and_checks(memory: *mut u8, pages: usize, rounds: u32) {
    for round in 0..rounds {
        fill(memory, pages, 0xf00d_0000 + round);
        // Time for anything that still thinks one of these frames is its own to write there.
        let before = COUNTED.load(SeqCst);
        until("the other CPU to get on", || COUNTED.load(SeqCst) >= before + 4);
        check(memory, pages, 0xf00d_0000 + round);
    }
}

hermes::ktest! {
    fn every_cpu_pages_at_once_and_keeps_what_it_wrote() {
        let memory = map(PAGES);
        SHARED.store(memory, SeqCst);
        reset();
        let before = paging::stats();
        let pagers = [&PAGER_0, &PAGER_1, &PAGER_2, &PAGER_3];
        for (cpu, pager) in pagers.iter().enumerate().take(CPUS) {
            pager.set_cpu_mask(cpu_bit(cpu));
            pager.start();
        }
        until("every CPU's thread", || READY.load(SeqCst) == CPUS);
        GO.store(1, SeqCst);
        for pager in pagers.iter().take(CPUS) {
            pager.join();
        }
        assert_eq!(FINISHED.load(SeqCst), CPUS);
        for (cpu, at) in WHERE.iter().enumerate().take(CPUS) {
            assert_eq!(at.load(SeqCst), cpu, "each on its own CPU");
        }
        assert_eq!(MOST_ACTIVE.load(SeqCst), CPUS, "all of them at once");
        let after = paging::stats();
        assert!(after.evictions() - before.evictions() > PAGES as u64, "{after:?}");
        assert!(after.page_ins - before.page_ins > PAGES as u64, "{after:?}");
        unmap(memory, PAGES);
        assert_eq!(mm::free_frames(), FRAMES, "all frames come back");
    }

    fn two_cpus_faulting_on_one_page_both_get_it_and_the_write_is_kept() {
        const ROUNDS: u32 = 200;
        let memory = map(1);
        SHARED.store(memory, SeqCst);
        reset();
        ABOUT_TO.store(0, SeqCst);
        set_current_cpu_mask(cpu_bit(0));
        FAULT_WRITER.set_cpu_mask(cpu_bit(1));
        FAULT_READER.set_cpu_mask(cpu_bit(2 % CPUS));
        FAULT_WRITER.start();
        FAULT_READER.start();
        let before = paging::stats();
        for round in 0..ROUNDS {
            let marker = 0x1000 + round;
            // SAFETY: just mapped, and the other two are waiting.
            unsafe {
                word_at(memory, 0, 0).write_volatile(marker);
                word_at(memory, 0, 1).write_volatile(0);
            }
            // By turns not in memory at all, and there but not written since it came.
            page_out(memory, PAGE).unwrap();
            if round % 2 == 1 {
                page_in(memory, PAGE).unwrap();
            }
            MARKER.store(marker, SeqCst);
            READ.store(0, SeqCst);
            START.give();
            START.give();
            AT_THE_GATE.take(Timeout::from_millis(PATIENCE as u64)).expect("the first is ready");
            AT_THE_GATE.take(Timeout::from_millis(PATIENCE as u64)).expect("the second is ready");
            GO.store(round as usize + 1, SeqCst);
            DONE.take(Timeout::from_millis(PATIENCE as u64)).expect("the first is done");
            DONE.take(Timeout::from_millis(PATIENCE as u64)).expect("the second is done");
            assert_eq!(READ.load(SeqCst), marker, "round {round}: read something else");
            // It was written, so it has to go to the store to go at all, and comes back with the write.
            let writes = WRITES.load(SeqCst);
            page_out(memory, PAGE).unwrap();
            assert_eq!(WRITES.load(SeqCst), writes + 1, "round {round}: nothing says it was written");
            // SAFETY: as above.
            assert_eq!(unsafe { word_at(memory, 0, 1).read_volatile() }, marker, "round {round}");
            // And having come back, it's as the store has it: going again takes no write.
            page_out(memory, PAGE).unwrap();
            assert_eq!(WRITES.load(SeqCst), writes + 1, "round {round}: written out though unchanged");
        }
        STOP.store(true, SeqCst);
        START.give();
        START.give();
        FAULT_WRITER.join();
        FAULT_READER.join();
        assert_eq!(WHERE[0].load(SeqCst), 1);
        assert_eq!(WHERE[1].load(SeqCst), 2 % CPUS);
        assert_eq!(ABOUT_TO.load(SeqCst), ROUNDS as usize * 2);
        let after = paging::stats();
        assert!(after.page_ins - before.page_ins >= ROUNDS as u64, "{after:?}");
        set_current_cpu_mask(ALL_CPUS);
        unmap(memory, 1);
        assert_eq!(mm::free_frames(), FRAMES);
    }

    fn a_page_sent_out_under_a_cpu_writing_it_loses_no_write() {
        let memory = map(1);
        SHARED.store(memory, SeqCst);
        reset();
        COUNTED.store(0, SeqCst);
        set_current_cpu_mask(cpu_bit(0));
        COUNTER.set_cpu_mask(cpu_bit(1));
        COUNTER.start();
        until("the counting thread", || READY.load(SeqCst) == 1);
        GO.store(1, SeqCst);
        let before = paging::stats();
        let mut went = 0;
        for _ in 0..2000 {
            // It counts between one of these and the next, or there's nothing for this to race.
            let counted = COUNTED.load(SeqCst);
            until("the count to go up", || COUNTED.load(SeqCst) != counted);
            let evictions = paging::stats().evictions();
            page_out(memory, PAGE).unwrap();
            went += paging::stats().evictions() - evictions;
        }
        STOP.store(true, SeqCst);
        COUNTER.join();
        assert_eq!(FINISHED.load(SeqCst), 1);
        assert_eq!(WHERE[0].load(SeqCst), 1, "on another CPU than this");
        assert!(went >= 1000, "the page was only in memory to go {went} times");
        let after = paging::stats();
        assert!(after.dirty_evictions - before.dirty_evictions >= 500, "{after:?}");
        // SAFETY: still mapped.
        assert_eq!(unsafe { word_at(memory, 0, 0).read_volatile() } as usize, COUNTED.load(SeqCst));
        set_current_cpu_mask(ALL_CPUS);
        unmap(memory, 1);
        assert_eq!(mm::free_frames(), FRAMES);
    }

    fn a_frame_is_nobody_elses_until_every_cpu_has_forgotten_the_page() {
        let page = map(1);
        let rest = map(FRAMES);
        SHARED.store(page, SeqCst);
        reset();
        COUNTED.store(0, SeqCst);
        set_current_cpu_mask(cpu_bit(0));
        COUNTER.set_cpu_mask(cpu_bit(1));
        COUNTER.start();
        until("the counting thread", || READY.load(SeqCst) == 1);
        GO.store(1, SeqCst);
        for round in 0..60 {
            // In its TLB, for certain: it's counting.
            let counted = COUNTED.load(SeqCst);
            until("the count to go up", || COUNTED.load(SeqCst) != counted);
            page_out(page, PAGE).unwrap();
            // Every frame there is, the one the page just left among them, is now written with
            // something else, while that CPU counts on. It must be counting somewhere else by now.
            fills_and_checks(rest, FRAMES, 1);
            let _ = round;
        }
        STOP.store(true, SeqCst);
        COUNTER.join();
        assert_eq!(FINISHED.load(SeqCst), 1);
        assert_eq!(WHERE[0].load(SeqCst), 1, "on another CPU than this");
        set_current_cpu_mask(ALL_CPUS);
        unmap(rest, FRAMES);
        unmap(page, 1);
        assert_eq!(mm::free_frames(), FRAMES);
    }

    fn a_page_another_cpu_is_using_is_not_the_one_that_goes() {
        let page = map(1);
        let rest = map(PAGES);
        // SAFETY: just mapped.
        unsafe { word_at(page, 0, 0).write_volatile(0x600d) };
        // In the store, so that it's as cheap to send out as any page here: only its use is in its favour.
        page_out(page, PAGE).unwrap();
        SHARED.store(page, SeqCst);
        reset();
        COUNTED.store(0, SeqCst);
        set_current_cpu_mask(cpu_bit(0));
        BUSY_READER.set_cpu_mask(cpu_bit(1));
        BUSY_READER.start();
        until("the reading thread", || READY.load(SeqCst) == 1);
        GO.store(1, SeqCst);
        until("the first reads", || COUNTED.load(SeqCst) >= 4);
        // Each of these needs a frame, so someone has to go, and the policy looks at who's been used,
        // clearing what says so as it looks. The page being read on the other CPU has been, every time,
        // but only if that CPU was made to forget it had: with the entry still in its TLB it reads on
        // without the entry ever saying so again, and the busiest page there is looks like the idlest.
        let once_through = |round: usize| {
            for at in 0..PAGES {
                // SAFETY: just mapped.
                let got = unsafe { word_at(rest, at, 0).read_volatile() };
                assert_eq!(got, 0, "round {round}");
                // And it's read again since, whatever the host is doing with that CPU.
                let counted = COUNTED.load(SeqCst);
                until("the page to be read again", || COUNTED.load(SeqCst) >= counted + 2);
            }
        };
        // Once to fill memory, when every page is as new as every other and any may go.
        once_through(0);
        let reader = READER.load(SeqCst);
        let before = paging::thread_stats(reader);
        let evictions = paging::stats().evictions();
        for round in 1..10 {
            once_through(round);
        }
        let went = paging::stats().evictions() - evictions;
        let after = paging::thread_stats(reader);
        STOP.store(true, SeqCst);
        BUSY_READER.join();
        assert_eq!(FINISHED.load(SeqCst), 1);
        assert_eq!(WHERE[0].load(SeqCst), 1, "on another CPU than this");
        assert!(went >= 1000, "only {went} pages had to go");
        assert_eq!(
            (after.page_ins - before.page_ins, after.zero_fills - before.zero_fills),
            (0, 0),
            "the page in use went, of {went} that did"
        );
        set_current_cpu_mask(ALL_CPUS);
        unmap(rest, PAGES);
        unmap(page, 1);
        assert_eq!(mm::free_frames(), FRAMES);
    }

    fn pages_go_out_from_under_a_cpu_that_is_mapping_and_unmapping() {
        let memory = map(PAGES);
        SHARED.store(memory, SeqCst);
        reset();
        COUNTED.store(0, SeqCst);
        set_current_cpu_mask(cpu_bit(0));
        MAPPER.set_cpu_mask(cpu_bit(1));
        MAPPER.start();
        until("the mapping thread", || READY.load(SeqCst) == 1);
        GO.store(1, SeqCst);
        let before = paging::stats();
        // Four times the frames there are, from here, so that everything the mapper touches is
        // something that had to be taken from this, and the other way about.
        fills_and_checks(memory, PAGES, 6);
        STOP.store(true, SeqCst);
        MAPPER.join();
        assert_eq!(FINISHED.load(SeqCst), 1);
        assert_eq!(WHERE[0].load(SeqCst), 1, "on another CPU than this");
        assert!(COUNTED.load(SeqCst) >= 24, "the mapper got round {} times", COUNTED.load(SeqCst));
        let after = paging::stats();
        assert!(after.evictions() - before.evictions() > PAGES as u64, "{after:?}");
        set_current_cpu_mask(ALL_CPUS);
        unmap(memory, PAGES);
        assert_eq!(mm::free_frames(), FRAMES, "all frames come back");
    }
}

hermes::ktest_main!("paging_smp");
