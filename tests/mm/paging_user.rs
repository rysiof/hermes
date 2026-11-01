//! Demand paging for user mode: faults from its own accesses, and from the kernel's during its system
//! calls, and what that all can't be used to get at.
#![no_std]
#![no_main]

include!("paging_common.rs");

use core::sync::atomic::AtomicU32;
use hermes::domain::{MemDomain, UserData};
use hermes::mm::paging::{self, page_out};
use hermes::mm::{self, MapFlags};
use hermes::sync::{Event, MsgQueue};
use hermes::thread::{Thread, ThreadEnd};
use hermes::user::{self, Error};

const FRAMES: usize = hermes_config::MM_FRAMES as usize;
const PAGES: usize = FRAMES * 3;

static A: MemDomain = MemDomain::new();
static B: MemDomain = MemDomain::new();

/// What the kernel has to say to what's in user mode, which it can reach.
struct Shared {
    /// The domain's own mapping.
    memory: AtomicUsize,
    /// One it may only read.
    read_only: AtomicUsize,
    /// One of the kernel's, and one of the other domain's, to not be able to reach.
    kernel: AtomicUsize,
    other: AtomicUsize,
    /// Handles: a semaphore each way, and the queue.
    ready: AtomicUsize,
    done: AtomicUsize,
    queue: AtomicUsize,
    event: AtomicUsize,
    /// A mapping that started out writable, and was made read-only.
    protected: AtomicUsize,
}

static SHARED: UserData<Shared> = UserData::new(Shared {
    memory: AtomicUsize::new(0),
    read_only: AtomicUsize::new(0),
    kernel: AtomicUsize::new(0),
    other: AtomicUsize::new(0),
    ready: AtomicUsize::new(0),
    done: AtomicUsize::new(0),
    queue: AtomicUsize::new(0),
    event: AtomicUsize::new(0),
    protected: AtomicUsize::new(0),
});

static READY: Semaphore = Semaphore::new(0, 1);
static DONE: Semaphore = Semaphore::new(0, 1);
static QUEUE: MsgQueue<[u32; 8], 2> = MsgQueue::new();
static EVENT: Event = Event::new();

fn memory() -> *mut u8 {
    SHARED.memory.load(SeqCst) as *mut u8
}

/// A page of the mapping that's away, as the kernel will make sure, while this waits.
fn wait_until_paged_out() {
    let done = SHARED.done.load(SeqCst);
    user::sem_give(done).unwrap();
    user::sem_take(SHARED.ready.load(SeqCst), hermes_abi_wait_forever()).unwrap();
}

fn hermes_abi_wait_forever() -> usize {
    usize::MAX
}

fn user_thrashes() {
    let memory = memory();
    fill(memory, PAGES, 0xa1a1);
    let mut rand = Rand(99);
    for _ in 0..PAGES * 4 {
        check_page(memory, rand.below(PAGES), 0xa1a1);
    }
    check(memory, PAGES, 0xa1a1);
}

fn user_system_calls_on_pages_that_are_away() {
    let memory = memory();
    let word = memory.cast::<u32>();
    // A message from a page, read by the kernel with interrupts masked, so it's pinned for that.
    for at in 0..8 {
        // SAFETY: the domain's own mapping.
        unsafe { word.add(at).write_volatile(0x100 + at as u32) };
    }
    wait_until_paged_out();
    // SAFETY: mapped for this thread's domain, and nothing else here has it as a reference.
    let message = unsafe { core::slice::from_raw_parts(memory, 32) };
    user::msgq_put(SHARED.queue.load(SeqCst), message, usize::MAX).unwrap();

    // A message to a page.
    wait_until_paged_out();
    // SAFETY: as above.
    let buffer = unsafe { core::slice::from_raw_parts_mut(memory.add(PAGE), 32) };
    user::msgq_get(SHARED.queue.load(SeqCst), buffer, usize::MAX).unwrap();
    // SAFETY: as above.
    assert_eq!(unsafe { memory.add(PAGE).cast::<u32>().add(3).read_volatile() }, 0x203);

    // A futex word, which is read under the lock too, when it says to sleep or not.
    // SAFETY: as above, and it's never been anything but atomic.
    let futex = unsafe { &*memory.add(2 * PAGE).cast::<AtomicU32>() };
    futex.store(5, SeqCst);
    wait_until_paged_out();
    assert_eq!(user::futex_wait(futex, 6, 0), Err(Error::Again));
    assert_eq!(futex.load(SeqCst), 5);

    // Console output: masked again, for a chunk at a time, and over a page boundary.
    // SAFETY: as above.
    let text = unsafe { memory.add(4 * PAGE - 6) };
    let words = b"from a page\n";
    for (at, byte) in words.iter().enumerate() {
        // SAFETY: as above.
        unsafe { text.add(at).write_volatile(*byte) };
    }
    wait_until_paged_out();
    // SAFETY: as above.
    let line = unsafe { core::slice::from_raw_parts(text, words.len()) };
    assert_eq!(user::write(line), Ok(words.len()));

    // A structure the kernel reads and writes by itself, with interrupts on, where it faults for it.
    wait_until_paged_out();
    user::event_post(SHARED.event.load(SeqCst), 4).unwrap();
    let got = user::event_wait(SHARED.event.load(SeqCst), 4, 0, usize::MAX).unwrap();
    assert_eq!(got, 4);

    // What can't be done with it: past its end, a buffer is a buffer, and nothing faults.
    // SAFETY: not read: the kernel looks at it first, and says no.
    let past = unsafe { core::slice::from_raw_parts(memory.add(PAGES * PAGE - 8), 16) };
    assert_eq!(user::write(past), Err(Error::BadAddress));
}

fn user_reads_past_the_end() {
    // SAFETY: not at all: it's the guard page.
    let _ = unsafe { memory().add(PAGES * PAGE).read_volatile() };
}

fn user_reads_before_the_start() {
    // SAFETY: as above.
    let _ = unsafe { memory().sub(1).read_volatile() };
}

fn user_writes_read_only() {
    let memory = SHARED.read_only.load(SeqCst) as *mut u8;
    // SAFETY: readable, as it says here. It's all zeros, fresh.
    assert_eq!(unsafe { memory.read_volatile() }, 0);
    // SAFETY: not at all.
    unsafe { memory.write_volatile(1) };
}

fn user_reads_kernels() {
    // SAFETY: not at all.
    let _ = unsafe { (SHARED.kernel.load(SeqCst) as *const u8).read_volatile() };
}

fn user_reads_other_domains() {
    // SAFETY: not at all.
    let _ = unsafe { (SHARED.other.load(SeqCst) as *const u8).read_volatile() };
}

fn user_makes_kernel_copy_what_is_not_its_own() {
    // SAFETY: not read: the kernel looks at it first, and says no.
    let line = unsafe { core::slice::from_raw_parts(SHARED.kernel.load(SeqCst) as *const u8, 4) };
    assert_eq!(user::write(line), Err(Error::BadAddress));
    // SAFETY: as above.
    let line = unsafe { core::slice::from_raw_parts(SHARED.other.load(SeqCst) as *const u8, 4) };
    assert_eq!(user::write(line), Err(Error::BadAddress));
}

fn user_has_kernel_write_where_it_no_longer_may() {
    // SAFETY: not written: the kernel looks at it first, and says no, rather than faulting itself.
    let buffer = unsafe { core::slice::from_raw_parts_mut(SHARED.protected.load(SeqCst) as *mut u8, 32) };
    assert_eq!(
        user::msgq_get(SHARED.queue.load(SeqCst), buffer, 0),
        Err(Error::BadAddress)
    );
}

/// Reads a page that's away, and stays around to be killed.
fn user_faults_and_stays() {
    // SAFETY: the domain's own mapping.
    let _ = unsafe { memory().read_volatile() };
    loop {
        user::yield_now();
    }
}

fn user_runs_data() {
    // SAFETY: not at all: its own memory, which isn't executable.
    let jump: fn() = unsafe { core::mem::transmute(memory()) };
    jump();
}

hermes::user_thread!(THRASHES, stack = 16384, domain = &A, priority = 10, user_thrashes);
hermes::user_thread!(
    CALLS,
    stack = 16384,
    domain = &A,
    priority = 10,
    user_system_calls_on_pages_that_are_away
);
hermes::user_thread!(
    PAST_END,
    stack = 4096,
    domain = &A,
    priority = 10,
    user_reads_past_the_end
);
hermes::user_thread!(
    BEFORE_START,
    stack = 4096,
    domain = &A,
    priority = 10,
    user_reads_before_the_start
);
hermes::user_thread!(
    WRITES_RO,
    stack = 4096,
    domain = &A,
    priority = 10,
    user_writes_read_only
);
hermes::user_thread!(
    READS_KERNEL,
    stack = 4096,
    domain = &A,
    priority = 10,
    user_reads_kernels
);
hermes::user_thread!(
    READS_OTHER,
    stack = 4096,
    domain = &A,
    priority = 10,
    user_reads_other_domains
);
hermes::user_thread!(
    COPIES,
    stack = 4096,
    domain = &A,
    priority = 10,
    user_makes_kernel_copy_what_is_not_its_own
);
hermes::user_thread!(
    WRITE_PROTECTED,
    stack = 4096,
    domain = &A,
    priority = 10,
    user_has_kernel_write_where_it_no_longer_may
);
hermes::user_thread!(STAYS, stack = 4096, domain = &A, priority = 10, user_faults_and_stays);
hermes::user_thread!(RUNS_DATA, stack = 4096, domain = &A, priority = 10, user_runs_data);

static KILL_RETURNED: AtomicBool = AtomicBool::new(false);

fn kills_stays() {
    STAYS.kill();
    KILL_RETURNED.store(true, SeqCst);
}

hermes::thread!(KILLER, stack = 16384, priority = 5, kills_stays);

fn setup() {
    static DONE_ALREADY: AtomicBool = AtomicBool::new(false);
    if DONE_ALREADY.swap(true, SeqCst) {
        return;
    }
    paging::set_store(ram_store(PAGES * 3));
    A.add_data(&SHARED).unwrap();
    let flags = MapFlags::RW.union(MapFlags::USER);
    let memory = mm::map_anon_for(A.id(), PAGES * PAGE, flags).unwrap();
    SHARED.memory.store(memory as usize, SeqCst);
    let read_only = mm::map_anon_for(A.id(), PAGE, MapFlags::USER).unwrap();
    SHARED.read_only.store(read_only as usize, SeqCst);
    let kernel = mm::map_anon(PAGE, MapFlags::RW).unwrap();
    SHARED.kernel.store(kernel as usize, SeqCst);
    let other = mm::map_anon_for(B.id(), PAGE, flags).unwrap();
    SHARED.other.store(other as usize, SeqCst);
    let protected = mm::map_anon_for(A.id(), PAGE, flags).unwrap();
    // SAFETY: nothing's using it yet.
    unsafe { mm::protect(protected, PAGE, MapFlags::USER) }.unwrap();
    SHARED.protected.store(protected as usize, SeqCst);
    SHARED.ready.store(A.grant_semaphore(&READY).unwrap(), SeqCst);
    SHARED.done.store(A.grant_semaphore(&DONE).unwrap(), SeqCst);
    SHARED.queue.store(A.grant_msgq(&QUEUE).unwrap(), SeqCst);
    SHARED.event.store(A.grant_event(&EVENT).unwrap(), SeqCst);
}

fn expect_fault(thread: &'static Thread) {
    setup();
    thread.start();
    thread.join();
    let end = thread.end().unwrap();
    assert!(matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
}

/// A page away, then let go on.
fn page_all_out() {
    DONE.take(Timeout::Forever).unwrap();
    page_out(SHARED.memory.load(SeqCst) as *const u8, PAGES * PAGE).unwrap();
    READY.give();
}

hermes::ktest! {
    fn user_mode_faults_bring_its_pages_in() {
        setup();
        let before = paging::stats();
        THRASHES.start();
        THRASHES.join();
        assert_eq!(THRASHES.end(), Some(ThreadEnd::Exited(0)));
        let after = paging::stats();
        assert!(after.evictions() - before.evictions() >= (PAGES - FRAMES) as u64, "{after:?}");
        assert!(after.page_ins - before.page_ins >= (PAGES - FRAMES) as u64);
    }

    fn system_calls_on_pages_that_are_away_work() {
        setup();
        CALLS.start();
        page_all_out();
        // The first message arrives, whole, from the page.
        let message = QUEUE.get(Timeout::Forever).unwrap();
        assert_eq!(message[0], 0x100);
        assert_eq!(message[7], 0x107);
        // Then the next is put there.
        page_all_out();
        QUEUE.put([0x200, 0x201, 0x202, 0x203, 0, 0, 0, 0], Timeout::Forever).unwrap();
        // Then the futex, the console, and an event.
        page_all_out();
        page_all_out();
        page_all_out();
        CALLS.join();
        assert_eq!(CALLS.end(), Some(ThreadEnd::Exited(0)));
    }

    fn the_guard_pages_stop_user_mode_too() {
        expect_fault(&PAST_END);
        expect_fault(&BEFORE_START);
    }

    fn user_mode_is_held_to_what_a_mapping_allows() {
        expect_fault(&WRITES_RO);
        expect_fault(&RUNS_DATA);
    }

    fn user_mode_cannot_reach_what_is_not_its_own() {
        let before = {
            setup();
            paging::stats()
        };
        expect_fault(&READS_KERNEL);
        expect_fault(&READS_OTHER);
        // Nothing even tried to bring those in for it.
        assert_eq!(paging::stats().zero_fills, before.zero_fills);
    }

    fn system_calls_are_held_to_it_too() {
        setup();
        COPIES.start();
        COPIES.join();
        assert_eq!(COPIES.end(), Some(ThreadEnd::Exited(0)));
    }

    fn what_system_calls_allow_follows_a_change_of_protection() {
        setup();
        WRITE_PROTECTED.start();
        WRITE_PROTECTED.join();
        assert_eq!(WRITE_PROTECTED.end(), Some(ThreadEnd::Exited(0)));
    }

    fn a_thread_with_a_page_on_its_way_is_killed_only_once_it_has_arrived() {
        setup();
        let memory = SHARED.memory.load(SeqCst) as *mut u8;
        page_out(memory, PAGES * PAGE).unwrap();
        // It has to have something there to read from the store.
        // SAFETY: the kernel can't reach this directly, but the store's read is what's being held.
        HOLD_READS.store(true, SeqCst);
        STAYS.start();
        ARRIVED.take(Timeout::Forever).unwrap();
        KILLER.start();
        // The killer has run, being the more urgent, and is waiting, and nothing ends while that's so.
        hermes::thread::sleep(20);
        assert!(!KILL_RETURNED.load(SeqCst), "it would have left a page on its way for ever");
        assert_eq!(STAYS.end(), None);
        HOLD_READS.store(false, SeqCst);
        LEAVE.give();
        KILLER.join();
        assert_eq!(STAYS.end(), Some(ThreadEnd::Killed));
        // Everything's as it should be, and that page is an ordinary one again.
        page_out(memory, PAGES * PAGE).unwrap();
    }

    fn a_domain_with_mappings_stays_until_they_go() {
        setup();
        assert!(hermes::domain::destroy(B.id()).is_err());
    }
}

hermes::ktest_main!("paging_user");
