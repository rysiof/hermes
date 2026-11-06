//! Synchronization from user mode: futexes, a mutex on one, events and message queues by handle.
//! Much of it is hostile on purpose, as everything user mode passes in has to be.
//!
//! A user thread can't report through a panic, since printing one needs the kernel's lock, which
//! faults. So on failure it exits with the line number, which `ok` below compares against zero.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::sync::{Event, Futex, MsgQueue, Semaphore};
use hermes::thread::{Thread, ThreadEnd, sleep};
use hermes::time::{Timeout, millis_to_ticks, now};
use hermes::user::{self, Error, WAIT_FOREVER, event_flags};

/// The simulator is one process, so no fault can happen there, but all the kernel checks by itself
/// still gets checked.
const ENFORCED: bool = !hermes_config::ARCH_POSIX;

/// Ends a user thread reporting the line, unless this is so.
macro_rules! must {
    ($condition:expr) => {
        if !$condition {
            user::exit(line!() as usize);
        }
    };
}

/// What a domain's threads share. It all lives in one region, because some boards have few.
struct Shared {
    word: Futex,
    second_word: Futex,
    mutex: user::Mutex<u32>,
    /// Left locked for good by a thread that dies holding it.
    dead_mutex: user::Mutex<u32>,
    mutex_rounds: AtomicUsize,
    flag: AtomicU32,
    order: AtomicU32,
    event: AtomicUsize,
    queue: AtomicUsize,
    bytes_queue: AtomicUsize,
    /// A further object each domain has: its semaphore, or its handle to the queue they share.
    other: AtomicUsize,
}

impl Shared {
    const fn new() -> Self {
        Self {
            word: Futex::new(0),
            second_word: Futex::new(0),
            mutex: user::Mutex::new(0),
            dead_mutex: user::Mutex::new(0),
            mutex_rounds: AtomicUsize::new(0),
            flag: AtomicU32::new(0),
            order: AtomicU32::new(0),
            event: AtomicUsize::new(0),
            queue: AtomicUsize::new(0),
            bytes_queue: AtomicUsize::new(0),
            other: AtomicUsize::new(0),
        }
    }

    fn reset(&self) {
        self.word.word().store(0, SeqCst);
        self.second_word.word().store(0, SeqCst);
        self.flag.store(0, SeqCst);
        self.order.store(0, SeqCst);
    }
}

// A word in plain kernel data, and one that can be read but not written.
static KERNEL_DATA: AtomicU32 = AtomicU32::new(0x1234_5678);
static READ_ONLY_WORD: u32 = 0;
static READ_ONLY_REQUEST: user::EventWait = user::EventWait {
    mask: 1,
    flags: event_flags::CONSUME,
    timeout_ms: 0,
    seen: 0,
};
static READ_ONLY_BYTES: [u8; 8] = [0x5a; 8];

static HOME: MemDomain = MemDomain::new();
/// Holds different objects at the same handles.
static AWAY: MemDomain = MemDomain::new();

/// One domain's data directly after the other's, so that running off the end of the first is
/// certain to land on what it isn't allowed, whatever the linker did with the rest.
#[repr(C)]
struct Neighbours {
    home: UserData<Shared>,
    away: UserData<Shared>,
}

static NEIGHBOURS: Neighbours = Neighbours {
    home: UserData::new(Shared::new()),
    away: UserData::new(Shared::new()),
};
const HOME_DATA: &UserData<Shared> = &NEIGHBOURS.home;
const AWAY_DATA: &UserData<Shared> = &NEIGHBOURS.away;
/// Holds nothing at all, beyond its stacks.
static EMPTY: MemDomain = MemDomain::new();

static EVENT: Event = Event::new();
static QUEUE: MsgQueue<u32, 2> = MsgQueue::new();
static BYTES: MsgQueue<[u8; 8], 2> = MsgQueue::new();
static SHARED_BYTES: MsgQueue<[u8; 8], 2> = MsgQueue::new();
static AWAY_SEMAPHORE: Semaphore = Semaphore::new(0, 1);

fn ok(thread: &'static Thread) {
    thread.join();
    assert_eq!(thread.end(), Some(ThreadEnd::Exited(0)));
}

/// The first case to run, whichever that is, sets up what they all share.
fn set_up() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, SeqCst) {
        HOME_DATA.reset();
        AWAY_DATA.reset();
        return;
    }
    HOME.add_data(HOME_DATA).unwrap();
    AWAY.add_data(AWAY_DATA).unwrap();
    HOME_DATA.event.store(HOME.grant_event(&EVENT).unwrap(), SeqCst);
    HOME_DATA.queue.store(HOME.grant_msgq(&QUEUE).unwrap(), SeqCst);
    HOME_DATA.bytes_queue.store(HOME.grant_msgq(&BYTES).unwrap(), SeqCst);
    AWAY_DATA
        .other
        .store(AWAY.grant_semaphore(&AWAY_SEMAPHORE).unwrap(), SeqCst);
    AWAY_DATA.queue.store(AWAY.grant_msgq(&SHARED_BYTES).unwrap(), SeqCst);
    HOME_DATA.other.store(HOME.grant_msgq(&SHARED_BYTES).unwrap(), SeqCst);
}

/// The word of another domain, by an address.
fn word_address(shared: &Shared) -> usize {
    shared.word.word().as_ptr() as usize
}

fn raw_wait(addr: usize, expected: usize, timeout: usize) -> Result<usize, Error> {
    // SAFETY: the point is that the kernel checks this.
    Error::from_wire(unsafe { hermes_arch_api::syscall(user::sys::FUTEX_WAIT, addr, expected, timeout, 0) })
}

fn raw_wake(addr: usize, count: usize) -> Result<usize, Error> {
    // SAFETY: as above.
    Error::from_wire(unsafe { hermes_arch_api::syscall(user::sys::FUTEX_WAKE, addr, count, 0, 0) })
}

fn raw_call(number: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> Result<usize, Error> {
    // SAFETY: as above.
    Error::from_wire(unsafe { hermes_arch_api::syscall(number, a0, a1, a2, a3) })
}

// ---- Futexes.

fn futex_refuses_to_wait_on_the_wrong_value() {
    let word = HOME_DATA.word.word();
    word.store(7, SeqCst);
    must!(user::futex_wait(word, 6, WAIT_FOREVER) == Err(Error::Again));
    must!(user::futex_wait(word, 7, 0) == Err(Error::TimedOut));
    must!(user::futex_wait(word, 7, 3) == Err(Error::TimedOut));
    must!(user::futex_wake(word, usize::MAX) == Ok(0));
}

fn waits_on_word_recording_1() {
    must!(user::futex_wait(HOME_DATA.word.word(), 0, WAIT_FOREVER).is_ok());
    append_order(1);
}

fn waits_on_word_recording_2() {
    must!(user::futex_wait(HOME_DATA.word.word(), 0, WAIT_FOREVER).is_ok());
    append_order(2);
}

fn append_order(digit: u32) {
    let order = &HOME_DATA.order;
    order.store(order.load(SeqCst) * 10 + digit, SeqCst);
}

// Below both waiters, so each wake gets the thread it wakes running before this goes on.
fn wakes_one_at_a_time() {
    let word = HOME_DATA.word.word();
    must!(user::futex_wake(word, 1) == Ok(1));
    must!(HOME_DATA.order.load(SeqCst) == 1);
    must!(user::futex_wake(word, 1) == Ok(1));
    must!(HOME_DATA.order.load(SeqCst) == 12);
    must!(user::futex_wake(word, 1) == Ok(0));
}

// Wakes for words nobody's on, and for nobody, before the real one.
fn wakes_nothing_and_says_so() {
    must!(user::futex_wake(HOME_DATA.second_word.word(), usize::MAX) == Ok(0));
    must!(HOME_DATA.order.load(SeqCst) == 0);
    must!(user::futex_wake(HOME_DATA.word.word(), 0) == Ok(0));
    must!(HOME_DATA.order.load(SeqCst) == 0);
    must!(user::futex_wake(HOME_DATA.word.word(), usize::MAX) == Ok(2));
    must!(HOME_DATA.order.load(SeqCst) == 12);
}

fn bad_futex_addresses_are_errors() {
    let bad: [usize; 8] = [
        0,
        1,
        usize::MAX - 3,
        usize::MAX,
        // Plain kernel data, which isn't this domain's to write.
        (&raw const KERNEL_DATA) as usize,
        // Readable but not writable.
        (&raw const READ_ONLY_WORD) as usize,
        word_address(AWAY_DATA),
        word_address(HOME_DATA) + 1,
    ];
    for addr in bad {
        must!(raw_wait(addr, 0, 0) == Err(Error::BadAddress));
        must!(raw_wait(addr, 0, 1) == Err(Error::BadAddress));
        must!(raw_wait(addr, 0, WAIT_FOREVER) == Err(Error::BadAddress));
        must!(raw_wake(addr, usize::MAX) == Err(Error::BadAddress));
    }
    // The last word of a region is fine, and one straddling its end isn't.
    let region = HOME_DATA.region();
    must!(raw_wake(region.start + region.size - 4, 1) == Ok(0));
    must!(raw_wake(region.start + region.size - 2, 1) == Err(Error::BadAddress));
    must!(raw_wake(region.start + region.size, 1) == Err(Error::BadAddress));
    // A value that can't be what a 32-bit word holds shouldn't be cut down until it can.
    if usize::BITS > 32 {
        let too_big = (u32::MAX as usize).wrapping_add(1);
        must!(raw_wait(word_address(HOME_DATA), too_big, WAIT_FOREVER) == Err(Error::Invalid));
    }
}

// Another domain trying to reach this one's waiters.
fn pokes_the_other_domains_word() {
    must!(raw_wake(word_address(HOME_DATA), usize::MAX) == Err(Error::BadAddress));
    must!(raw_wait(word_address(HOME_DATA), 0, 0) == Err(Error::BadAddress));
}

fn waits_for_the_flag_on_word() {
    while HOME_DATA.flag.load(SeqCst) == 0 {
        let _ = user::futex_wait(HOME_DATA.word.word(), 0, WAIT_FOREVER);
    }
}

// Gets a wake and uses it, then waits on something else to be killed at.
fn waits_on_kernel_word_then_second_recording_1() {
    must!(user::futex_wait(HOME_DATA.word.word(), 0, WAIT_FOREVER).is_ok());
    append_order(1);
    let _ = user::futex_wait(HOME_DATA.second_word.word(), 0, WAIT_FOREVER);
    user::exit(0xbad);
}

fn wakes_one_then_kills_it() {
    assert_eq!(HOME_DATA.word.wake(1), 1);
    T_WAITER_1.kill();
    assert_eq!(T_WAITER_1.end(), Some(ThreadEnd::Killed));
}

hermes::thread!(WAKES_AND_KILLS, stack = 4096, priority = 3, wakes_one_then_kills_it);

static WOKEN_WORD_ISR: AtomicU32 = AtomicU32::new(0);

fn wakes_word_in_isr() {
    WOKEN_WORD_ISR.store(HOME_DATA.word.wake(1) as u32, SeqCst);
}

fn wakes_kernel_waiter() {
    HOME_DATA.word.word().store(1, SeqCst);
    must!(user::futex_wake(HOME_DATA.word.word(), usize::MAX) == Ok(1));
}

// ---- The mutex in user mode.

const ROUNDS: usize = 150;

fn hammers_the_mutex() {
    for round in 0..ROUNDS {
        let mut value = HOME_DATA.mutex.lock();
        let seen = *value;
        // Others are given every chance to get in here, if nothing stops them.
        if round % 8 == 0 {
            user::sleep(1);
        } else {
            user::yield_now();
        }
        *value = seen + 1;
    }
    HOME_DATA.mutex_rounds.fetch_add(1, SeqCst);
}

fn locks_it_all_alone() {
    for _ in 0..1000 {
        let mut value = HOME_DATA.mutex.lock();
        *value += 1;
    }
}

fn keeps_the_mutex_and_finishes() {
    let guard = HOME_DATA.dead_mutex.try_lock();
    must!(guard.is_some());
    core::mem::forget(guard);
}

fn finds_the_mutex_held_by_the_dead() {
    must!(HOME_DATA.dead_mutex.try_lock().is_none());
    must!(HOME_DATA.dead_mutex.lock_timeout(0).err() == Some(Error::TimedOut));
    must!(HOME_DATA.dead_mutex.lock_timeout(3).err() == Some(Error::TimedOut));
}

// Holds it until woken, and has more to do after the two below have queued up behind it.
fn holds_mutex_until_woken() {
    let guard = HOME_DATA.mutex.try_lock();
    must!(guard.is_some());
    must!(user::futex_wait(HOME_DATA.second_word.word(), 0, WAIT_FOREVER).is_ok());
    drop(guard);
}

fn waits_for_mutex_and_gets_killed() {
    let _ = HOME_DATA.mutex.lock();
    HOME_DATA.flag.fetch_add(1, SeqCst);
}

fn takes_the_mutex_after_a_waiter_died() {
    let mut value = HOME_DATA.mutex.lock();
    *value = 99;
}

// ---- Events.

fn event_handle() -> usize {
    HOME_DATA.event.load(SeqCst)
}

fn event_wait_and_report() {
    let seen = user::event_wait(event_handle(), 0b0110, event_flags::ALL, WAIT_FOREVER);
    must!(seen == Ok(0b0110));
    HOME_DATA.flag.store(1, SeqCst);
}

fn event_takes_any() {
    let seen = user::event_wait(event_handle(), 1, event_flags::CONSUME, WAIT_FOREVER);
    must!(seen == Ok(1));
    HOME_DATA.flag.fetch_add(1, SeqCst);
}

fn event_posts_and_clears() {
    let handle = event_handle();
    must!(user::event_post(handle, 0b1001).is_ok());
    must!(user::event_clear(handle, 0b0001).is_ok());
}

// On a 32-bit target a set with its top bits on looks just like an error code, if it's returned.
fn event_top_bits_arrive_intact() {
    let handle = event_handle();
    must!(user::event_post(handle, u32::MAX).is_ok());
    must!(user::event_wait(handle, u32::MAX, event_flags::ALL, 0) == Ok(u32::MAX));
    must!(user::event_wait(handle, 0xffff_fff5, 0, 0) == Ok(0xffff_fff5));
    must!(user::event_wait(handle, 0xffff_fff5, event_flags::CONSUME, 0) == Ok(0xffff_fff5));
    must!(user::event_wait(handle, 0xffff_fff5, 0, 0) == Err(Error::TimedOut));
    must!(user::event_clear(handle, u32::MAX).is_ok());
}

fn bad_event_requests_are_errors() {
    let handle = event_handle();
    must!(user::event_wait(handle, 0, 0, WAIT_FOREVER) == Err(Error::Invalid));
    must!(user::event_wait(handle, 1, 1 << 7, WAIT_FOREVER) == Err(Error::Invalid));
    must!(user::event_wait(handle, 1, 0, 0) == Err(Error::TimedOut));
    must!(user::event_wait(handle, 1, 0, 2) == Err(Error::TimedOut));
    let wait = |address: usize| raw_call(user::sys::EVENT_WAIT, handle, address, 0, 0);
    must!(wait(0) == Err(Error::BadAddress));
    must!(wait(usize::MAX - 7) == Err(Error::BadAddress));
    must!(wait(word_address(AWAY_DATA)) == Err(Error::BadAddress));
    must!(wait(word_address(HOME_DATA) + 1) == Err(Error::BadAddress));
    if ENFORCED {
        must!(wait((&raw const KERNEL_DATA) as usize) == Err(Error::BadAddress));
    }
    // The bit it asks for is set, but it can't be told so. It shouldn't be consumed by trying.
    must!(user::event_post(handle, 1).is_ok());
    must!(wait((&raw const READ_ONLY_REQUEST) as usize) == Err(Error::BadAddress));
    must!(user::event_wait(handle, 1, event_flags::CONSUME, 0) == Ok(1));
    if usize::BITS > 32 {
        let too_big = (u32::MAX as usize).wrapping_add(1);
        must!(raw_call(user::sys::EVENT_POST, handle, too_big, 0, 0) == Err(Error::Invalid));
        must!(raw_call(user::sys::EVENT_CLEAR, handle, too_big, 0, 0) == Err(Error::Invalid));
    }
}

fn event_stuck_waiter() {
    let _ = user::event_wait(event_handle(), 1, event_flags::CONSUME, WAIT_FOREVER);
    user::exit(0xbad);
}

// ---- Message queues.

fn queue_handle() -> usize {
    HOME_DATA.queue.load(SeqCst)
}

fn bytes_handle() -> usize {
    HOME_DATA.bytes_queue.load(SeqCst)
}

fn get_u32(handle: usize, timeout_ms: usize) -> Result<u32, Error> {
    let mut bytes = [0; 4];
    user::msgq_get(handle, &mut bytes, timeout_ms)?;
    Ok(u32::from_ne_bytes(bytes))
}

fn put_u32(handle: usize, value: u32, timeout_ms: usize) -> Result<(), Error> {
    user::msgq_put(handle, &value.to_ne_bytes(), timeout_ms)
}

fn msgq_blocks_for_kernel_put() {
    must!(get_u32(queue_handle(), 0) == Err(Error::TimedOut));
    must!(get_u32(queue_handle(), 2) == Err(Error::TimedOut));
    HOME_DATA.flag.store(1, SeqCst);
    must!(get_u32(queue_handle(), WAIT_FOREVER) == Ok(0x1234));
    must!(put_u32(queue_handle(), 0x5678, WAIT_FOREVER).is_ok());
}

fn msgq_fills_and_blocks_for_kernel_get() {
    let handle = queue_handle();
    must!(put_u32(handle, 1, 0).is_ok());
    must!(put_u32(handle, 2, 0).is_ok());
    must!(put_u32(handle, 3, 0) == Err(Error::TimedOut));
    must!(put_u32(handle, 3, 2) == Err(Error::TimedOut));
    HOME_DATA.flag.store(1, SeqCst);
    must!(put_u32(handle, 3, WAIT_FOREVER).is_ok());
}

fn bad_message_buffers_are_errors() {
    let handle = bytes_handle();
    let mut buffer = [0u8; 8];
    // Wrong sizes.
    must!(user::msgq_put(handle, &buffer[..7], 0) == Err(Error::Invalid));
    must!(user::msgq_put(handle, &[0; 9], 0) == Err(Error::Invalid));
    must!(user::msgq_get(handle, &mut buffer[..0], 0) == Err(Error::Invalid));
    let call = |number: usize, addr: usize| raw_call(number, handle, addr, 8, 0);
    for bad in [usize::MAX - 3, word_address(AWAY_DATA)] {
        must!(call(user::sys::MSGQ_PUT, bad) == Err(Error::BadAddress));
        must!(call(user::sys::MSGQ_GET, bad) == Err(Error::BadAddress));
    }
    // Address zero is flash on this board, and all of user mode can read the image.
    if !hermes_config::CPU_CORTEX_M {
        must!(call(user::sys::MSGQ_PUT, 0) == Err(Error::BadAddress));
    }
    must!(call(user::sys::MSGQ_GET, 0) == Err(Error::BadAddress));
    // A buffer that begins fine, and runs off the end of what it's allowed.
    let region = HOME_DATA.region();
    must!(call(user::sys::MSGQ_PUT, region.start + region.size - 4) == Err(Error::BadAddress));
    must!(call(user::sys::MSGQ_GET, region.start + region.size - 4) == Err(Error::BadAddress));
    if ENFORCED {
        // It would make kernel data readable, by putting it in a queue and getting it back.
        must!(call(user::sys::MSGQ_PUT, (&raw const KERNEL_DATA) as usize) == Err(Error::BadAddress));
        must!(call(user::sys::MSGQ_GET, (&raw const KERNEL_DATA) as usize) == Err(Error::BadAddress));
    }
    // Sending from read-only memory is fine. Receiving into it isn't, and mustn't lose the message.
    must!(call(user::sys::MSGQ_PUT, (&raw const READ_ONLY_BYTES) as usize).is_ok());
    must!(call(user::sys::MSGQ_GET, (&raw const READ_ONLY_BYTES) as usize) == Err(Error::BadAddress));
    must!(user::msgq_get(handle, &mut buffer, 0).is_ok());
    must!(buffer == READ_ONLY_BYTES);
}

fn msgq_waits_and_gets_killed() {
    let _ = get_u32(queue_handle(), WAIT_FOREVER);
    user::exit(0xbad);
}

// ---- Between two domains, by a queue both were given.

fn sends_across_domains() {
    must!(user::msgq_put(HOME_DATA.other.load(SeqCst), b"across!!", WAIT_FOREVER).is_ok());
}

fn receives_across_domains() {
    let mut buffer = [0; 8];
    must!(user::msgq_get(AWAY_DATA.queue.load(SeqCst), &mut buffer, WAIT_FOREVER).is_ok());
    must!(&buffer == b"across!!");
}

// ---- Handles that aren't what they should be.

fn no_handles_at_all() {
    must!(user::event_post(0, 1) == Err(Error::BadHandle));
    must!(user::event_clear(0, 1) == Err(Error::BadHandle));
    must!(user::event_wait(0, 1, 0, 0) == Err(Error::BadHandle));
    must!(user::msgq_put(0, &[0; 4], 0) == Err(Error::BadHandle));
    must!(user::msgq_get(0, &mut [0; 4], 0) == Err(Error::BadHandle));
    must!(user::event_post(usize::MAX, 1) == Err(Error::BadHandle));
    must!(user::msgq_put(usize::MAX, &[0; 4], 0) == Err(Error::BadHandle));
}

fn handles_of_the_wrong_kind() {
    let semaphore = AWAY_DATA.other.load(SeqCst);
    must!(user::sem_give(semaphore).is_ok());
    must!(user::event_post(semaphore, 1) == Err(Error::BadHandle));
    must!(user::event_wait(semaphore, 1, 0, 0) == Err(Error::BadHandle));
    must!(user::msgq_put(semaphore, &[0; 4], 0) == Err(Error::BadHandle));
    let queue = AWAY_DATA.queue.load(SeqCst);
    must!(user::sem_take(queue, 0) == Err(Error::BadHandle));
    must!(user::event_post(queue, 1) == Err(Error::BadHandle));
    // It has handles, but not the ones of HOME, whichever those numbers are for it.
    let mut buffer = [0; 8];
    let beyond = AWAY_DATA.queue.load(SeqCst) + 1;
    must!(user::msgq_get(beyond, &mut buffer, 0) == Err(Error::BadHandle));
    must!(user::event_post(beyond, 1) == Err(Error::BadHandle));
}

hermes::user_thread!(
    T_WRONG_VALUE,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    futex_refuses_to_wait_on_the_wrong_value
);
hermes::user_thread!(
    T_WAITER_1,
    stack = 8192,
    domain = &HOME,
    priority = 4,
    waits_on_word_recording_1
);
hermes::user_thread!(
    T_WAITER_2,
    stack = 8192,
    domain = &HOME,
    priority = 5,
    waits_on_word_recording_2
);
hermes::user_thread!(
    T_WAKE_ONE,
    stack = 8192,
    domain = &HOME,
    priority = 6,
    wakes_one_at_a_time
);
hermes::user_thread!(
    T_WAKE_NONE,
    stack = 8192,
    domain = &HOME,
    priority = 6,
    wakes_nothing_and_says_so
);
hermes::user_thread!(
    T_BAD_ADDRESSES,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    bad_futex_addresses_are_errors
);
hermes::user_thread!(
    T_POKES,
    stack = 8192,
    domain = &AWAY,
    priority = 10,
    pokes_the_other_domains_word
);
hermes::user_thread!(
    T_WAITS_FLAG,
    stack = 8192,
    domain = &HOME,
    priority = 5,
    waits_for_the_flag_on_word
);
hermes::user_thread!(
    T_WAKE_KERNEL,
    stack = 8192,
    domain = &HOME,
    priority = 20,
    wakes_kernel_waiter
);
hermes::user_thread!(
    T_THEN_SECOND,
    stack = 8192,
    domain = &HOME,
    priority = 4,
    waits_on_kernel_word_then_second_recording_1
);
hermes::user_thread!(
    T_HAMMER_A,
    stack = 8192,
    domain = &HOME,
    priority = 20,
    hammers_the_mutex
);
hermes::user_thread!(
    T_HAMMER_B,
    stack = 8192,
    domain = &HOME,
    priority = 20,
    hammers_the_mutex
);
hermes::user_thread!(
    T_HAMMER_C,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    hammers_the_mutex
);
hermes::user_thread!(T_ALONE, stack = 8192, domain = &HOME, priority = 10, locks_it_all_alone);
hermes::user_thread!(
    T_KEEPS,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    keeps_the_mutex_and_finishes
);
hermes::user_thread!(
    T_FINDS_DEAD,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    finds_the_mutex_held_by_the_dead
);
hermes::user_thread!(
    T_HOLDER,
    stack = 8192,
    domain = &HOME,
    priority = 4,
    holds_mutex_until_woken
);
hermes::user_thread!(
    T_MUTEX_VICTIM,
    stack = 8192,
    domain = &HOME,
    priority = 5,
    waits_for_mutex_and_gets_killed
);
hermes::user_thread!(
    T_AFTER_VICTIM,
    stack = 8192,
    domain = &HOME,
    priority = 6,
    takes_the_mutex_after_a_waiter_died
);
hermes::user_thread!(
    T_EVENT_WAIT,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    event_wait_and_report
);
hermes::user_thread!(
    T_EVENT_TAKE_1,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    event_takes_any
);
hermes::user_thread!(
    T_EVENT_TAKE_2,
    stack = 8192,
    domain = &HOME,
    priority = 11,
    event_takes_any
);
hermes::user_thread!(
    T_EVENT_POSTS,
    stack = 8192,
    domain = &HOME,
    priority = 20,
    event_posts_and_clears
);
hermes::user_thread!(
    T_EVENT_TOP,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    event_top_bits_arrive_intact
);
hermes::user_thread!(
    T_EVENT_BAD,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    bad_event_requests_are_errors
);
hermes::user_thread!(
    T_EVENT_STUCK,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    event_stuck_waiter
);
hermes::user_thread!(
    T_QUEUE_GETS,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    msgq_blocks_for_kernel_put
);
hermes::user_thread!(
    T_QUEUE_PUTS,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    msgq_fills_and_blocks_for_kernel_get
);
hermes::user_thread!(
    T_QUEUE_BAD,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    bad_message_buffers_are_errors
);
hermes::user_thread!(
    T_QUEUE_STUCK,
    stack = 8192,
    domain = &HOME,
    priority = 10,
    msgq_waits_and_gets_killed
);
hermes::user_thread!(
    T_SENDS,
    stack = 8192,
    domain = &HOME,
    priority = 11,
    sends_across_domains
);
hermes::user_thread!(
    T_RECEIVES,
    stack = 8192,
    domain = &AWAY,
    priority = 10,
    receives_across_domains
);
hermes::user_thread!(
    T_NO_HANDLES,
    stack = 8192,
    domain = &EMPTY,
    priority = 10,
    no_handles_at_all
);
hermes::user_thread!(
    T_WRONG_KIND,
    stack = 8192,
    domain = &AWAY,
    priority = 10,
    handles_of_the_wrong_kind
);

hermes::ktest! {
    fn a_futex_wait_looks_at_the_value_and_can_time_out() {
        set_up();
        T_WRONG_VALUE.start();
        ok(&T_WRONG_VALUE);
    }

    fn a_futex_wake_reaches_threads_of_the_domain_in_order_of_urgency() {
        set_up();
        T_WAITER_2.start();
        T_WAITER_1.start();
        assert_eq!(HOME_DATA.order.load(SeqCst), 0, "both should be waiting");
        T_WAKE_ONE.start();
        ok(&T_WAITER_1);
        ok(&T_WAITER_2);
        ok(&T_WAKE_ONE);
    }

    fn a_futex_wake_only_reaches_the_word_it_names_and_as_many_as_it_says() {
        set_up();
        T_WAITER_2.start();
        T_WAITER_1.start();
        T_WAKE_NONE.start();
        ok(&T_WAKE_NONE);
        ok(&T_WAITER_1);
        ok(&T_WAITER_2);
    }

    fn bad_futex_addresses_are_refused_and_harm_nothing() {
        set_up();
        let before = KERNEL_DATA.load(SeqCst);
        T_BAD_ADDRESSES.start();
        ok(&T_BAD_ADDRESSES);
        assert_eq!(KERNEL_DATA.load(SeqCst), before);
        assert_eq!(READ_ONLY_WORD, 0);
    }

    fn another_domain_cannot_reach_a_domains_futex_waiters() {
        set_up();
        T_WAITS_FLAG.start();
        T_POKES.start();
        ok(&T_POKES);
        assert_eq!(T_WAITS_FLAG.end(), None, "the waiter should still be waiting");
        assert_eq!(HOME_DATA.word.wake(1), 1, "and be right where it was");
        // That woke it, but with nothing changed, so it waits again.
        HOME_DATA.flag.store(1, SeqCst);
        assert_eq!(HOME_DATA.word.wake(1), 1);
        ok(&T_WAITS_FLAG);
    }

    fn a_waiter_killed_while_waiting_is_gone_from_the_queue() {
        set_up();
        for _ in 0..3 {
            HOME_DATA.reset();
            T_WAITS_FLAG.start();
            T_WAITS_FLAG.kill();
            assert_eq!(T_WAITS_FLAG.end(), Some(ThreadEnd::Killed));
            assert_eq!(HOME_DATA.word.wake(usize::MAX), 0, "only the dead were there");
        }
    }

    fn a_wake_on_its_way_to_a_killed_thread_goes_to_the_next_waiter() {
        set_up();
        T_WAITER_1.start();
        T_WAITER_2.start();
        // More urgent than both: it wakes the first, which has no chance to run before the kill.
        WAKES_AND_KILLS.start();
        WAKES_AND_KILLS.join();
        ok(&T_WAITER_2);
        assert_eq!(HOME_DATA.order.load(SeqCst), 2, "only the second lived to say so");
    }

    fn a_wake_that_was_used_is_not_passed_on_by_a_later_kill() {
        set_up();
        T_THEN_SECOND.start();
        T_WAITER_2.start();
        assert_eq!(HOME_DATA.word.wake(1), 1);
        assert_eq!(HOME_DATA.order.load(SeqCst), 1, "the first has it, and is waiting on the second word");
        T_THEN_SECOND.kill();
        assert_eq!(T_WAITER_2.end(), None, "nobody woke this");
        assert_eq!(HOME_DATA.word.wake(1), 1);
        ok(&T_WAITER_2);
    }

    fn a_kernel_thread_and_a_user_thread_can_share_a_futex() {
        set_up();
        // A kernel thread waits and a user thread wakes it.
        T_WAKE_KERNEL.start();
        // It's less urgent than this thread, so it hasn't begun, and this waits for it. If it had
        // set the word by then, that would be a change, and there would be no wait.
        let _ = HOME_DATA.word.wait(0, Timeout::from_millis(10_000));
        assert_eq!(HOME_DATA.word.word().load(SeqCst), 1);
        ok(&T_WAKE_KERNEL);
    }

    fn an_interrupt_handler_can_wake_a_user_thread() {
        set_up();
        T_WAITER_1.start();
        WOKEN_WORD_ISR.store(0, SeqCst);
        hermes::irq::connect(hermes::irq::SOFT_LINE, 1, wakes_word_in_isr).unwrap();
        hermes::irq::raise_soft();
        ok(&T_WAITER_1);
        hermes::irq::disconnect(hermes::irq::SOFT_LINE);
        assert_eq!(WOKEN_WORD_ISR.load(SeqCst), 1);
    }

    fn the_mutex_excludes_threads_of_a_domain_at_any_priority() {
        set_up();
        *HOME_DATA.mutex.try_lock().unwrap() = 0;
        HOME_DATA.mutex_rounds.store(0, SeqCst);
        T_HAMMER_A.start();
        T_HAMMER_B.start();
        T_HAMMER_C.start();
        ok(&T_HAMMER_C);
        ok(&T_HAMMER_A);
        ok(&T_HAMMER_B);
        assert_eq!(HOME_DATA.mutex_rounds.load(SeqCst), 3);
        assert_eq!(*HOME_DATA.mutex.try_lock().unwrap(), 3 * ROUNDS as u32);
    }

    fn the_mutex_needs_no_system_calls_while_nobody_is_waiting() {
        set_up();
        *HOME_DATA.mutex.try_lock().unwrap() = 0;
        let before = hermes::syscall_count();
        T_ALONE.start();
        ok(&T_ALONE);
        let calls = hermes::syscall_count() - before;
        // All it should have needed was to end.
        assert!(calls <= 2, "{calls} system calls");
        assert_eq!(*HOME_DATA.mutex.try_lock().unwrap(), 1000);
    }

    fn a_mutex_whose_holder_died_stays_held_but_can_be_timed_out_on() {
        set_up();
        T_KEEPS.start();
        ok(&T_KEEPS);
        T_FINDS_DEAD.start();
        ok(&T_FINDS_DEAD);
    }

    fn a_waiter_killed_while_waiting_for_the_mutex_is_no_trouble() {
        set_up();
        T_HOLDER.start();
        T_MUTEX_VICTIM.start();
        T_AFTER_VICTIM.start();
        // All three are above this thread, so one holds it, and two are in the queue.
        T_MUTEX_VICTIM.kill();
        // The holder lets go on being woken, and its wake has to find the one that's left.
        assert_eq!(HOME_DATA.second_word.wake(1), 1);
        ok(&T_HOLDER);
        ok(&T_AFTER_VICTIM);
        assert_eq!(*HOME_DATA.mutex.try_lock().unwrap(), 99);
        assert_eq!(HOME_DATA.flag.load(SeqCst), 0, "the victim never got it");
    }

    fn events_work_by_handle_and_block_in_user_mode() {
        set_up();
        EVENT.clear(u32::MAX);
        HOME_DATA.flag.store(0, SeqCst);
        T_EVENT_WAIT.start();
        EVENT.post(0b0010);
        assert_eq!(HOME_DATA.flag.load(SeqCst), 0, "it wants both bits");
        EVENT.post(0b0100);
        ok(&T_EVENT_WAIT);
        assert_eq!(HOME_DATA.flag.load(SeqCst), 1);
        assert_eq!(EVENT.bits(), 0b0110, "and it left them set");
        EVENT.clear(u32::MAX);
    }

    fn a_consuming_user_wait_takes_the_bit_from_the_others() {
        set_up();
        EVENT.clear(u32::MAX);
        HOME_DATA.flag.store(0, SeqCst);
        T_EVENT_TAKE_1.start();
        T_EVENT_TAKE_2.start();
        EVENT.post(1);
        ok(&T_EVENT_TAKE_1);
        assert_eq!(HOME_DATA.flag.load(SeqCst), 1);
        assert_eq!(T_EVENT_TAKE_2.end(), None);
        EVENT.post(1);
        ok(&T_EVENT_TAKE_2);
        assert_eq!(EVENT.bits(), 0);
    }

    fn user_mode_can_post_and_clear_events_for_a_kernel_thread() {
        set_up();
        EVENT.clear(u32::MAX);
        T_EVENT_POSTS.start();
        assert_eq!(EVENT.wait_any(0b1000, Timeout::from_millis(10_000)), Ok(0b1000));
        ok(&T_EVENT_POSTS);
        assert_eq!(EVENT.bits(), 0b1000);
        EVENT.clear(u32::MAX);
    }

    fn event_bits_that_look_like_error_codes_arrive_intact() {
        set_up();
        EVENT.clear(u32::MAX);
        T_EVENT_TOP.start();
        ok(&T_EVENT_TOP);
    }

    fn bad_event_requests_are_refused_and_lose_nothing() {
        set_up();
        EVENT.clear(u32::MAX);
        T_EVENT_BAD.start();
        ok(&T_EVENT_BAD);
    }

    fn a_killed_event_waiter_consumes_nothing() {
        set_up();
        EVENT.clear(u32::MAX);
        T_EVENT_STUCK.start();
        T_EVENT_STUCK.kill();
        EVENT.post(1);
        assert_eq!(EVENT.bits(), 1, "the dead shouldn't have taken it");
        EVENT.clear(u32::MAX);
    }

    fn message_queues_work_by_handle_and_block_in_user_mode() {
        set_up();
        T_QUEUE_GETS.start();
        until_flag_is_up();
        QUEUE.put(0x1234, Timeout::from_millis(10_000)).unwrap();
        assert_eq!(QUEUE.get(Timeout::from_millis(10_000)), Ok(0x5678));
        ok(&T_QUEUE_GETS);
    }

    fn a_user_thread_blocks_on_a_full_queue_until_room_appears() {
        set_up();
        T_QUEUE_PUTS.start();
        until_flag_is_up();
        assert_eq!(QUEUE.get(Timeout::from_millis(10_000)), Ok(1));
        assert_eq!(QUEUE.get(Timeout::from_millis(10_000)), Ok(2));
        assert_eq!(QUEUE.get(Timeout::from_millis(10_000)), Ok(3));
        ok(&T_QUEUE_PUTS);
    }

    fn bad_message_buffers_are_refused_and_lose_nothing() {
        set_up();
        T_QUEUE_BAD.start();
        ok(&T_QUEUE_BAD);
        assert!(BYTES.is_empty());
    }

    fn a_killed_reader_is_not_handed_messages() {
        set_up();
        T_QUEUE_STUCK.start();
        T_QUEUE_STUCK.kill();
        QUEUE.put(9, Timeout::NoWait).unwrap();
        assert_eq!(QUEUE.len(), 1, "it should have gone in the queue, not to the dead");
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(9));
    }

    fn two_domains_can_talk_through_a_queue_both_were_given() {
        set_up();
        T_RECEIVES.start();
        T_SENDS.start();
        ok(&T_RECEIVES);
        ok(&T_SENDS);
    }

    fn a_handle_not_granted_is_refused() {
        set_up();
        T_NO_HANDLES.start();
        ok(&T_NO_HANDLES);
    }

    fn a_handle_of_the_wrong_kind_is_refused() {
        set_up();
        T_WRONG_KIND.start();
        ok(&T_WRONG_KIND);
        assert_eq!(AWAY_SEMAPHORE.take(Timeout::NoWait), Ok(()));
    }

    fn the_kernel_is_still_fine_at_the_end_of_all_that() {
        let before = now();
        sleep(2);
        assert!(now() - before >= millis_to_ticks(2));
    }
}

/// Waits for a user thread above this one to get to something it does next. Since this thread
/// can't run until it blocks, it has done what comes straight after by the time this returns.
fn until_flag_is_up() {
    let deadline = now() + millis_to_ticks(10_000);
    while HOME_DATA.flag.load(SeqCst) == 0 {
        assert!(now() < deadline, "timed out waiting");
        sleep(1);
    }
    HOME_DATA.flag.store(0, SeqCst);
}

hermes::ktest_main!("user_sync");
