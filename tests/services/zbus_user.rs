//! Publishing and reading zbus channels from user mode, by handle. Much of it is hostile on purpose,
//! as everything user mode passes in has to be.
//!
//! A user thread can't report through a panic, so on failure it exits with the line number, which
//! `ok` below compares against zero.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::sync::{MsgQueue, Semaphore};
use hermes::thread::{Thread, ThreadEnd, sleep};
use hermes::time::{Timeout, millis_to_ticks, now};
use hermes::user::{self, Error, WAIT_FOREVER};
use hermes::zbus::{ChannelRef, Listener, Subscriber, ZbusError};

/// The simulator is one process, so nothing there can fault, but all the kernel checks by itself
/// still gets checked.
const ENFORCED: bool = !hermes_config::ARCH_POSIX;

macro_rules! must {
    ($condition:expr) => {
        if !$condition {
            user::exit(line!() as usize);
        }
    };
}

struct Shared {
    channel: AtomicUsize,
    small: AtomicUsize,
    stuck: AtomicUsize,
    held: AtomicUsize,
    queue: AtomicUsize,
    semaphore: AtomicUsize,
    flag: AtomicU32,
}

impl Shared {
    const fn new() -> Self {
        Self {
            channel: AtomicUsize::new(0),
            small: AtomicUsize::new(0),
            stuck: AtomicUsize::new(0),
            held: AtomicUsize::new(0),
            queue: AtomicUsize::new(0),
            semaphore: AtomicUsize::new(0),
            flag: AtomicU32::new(0),
        }
    }
}

static HOME: MemDomain = MemDomain::new();
static AWAY: MemDomain = MemDomain::new();
static HOME_DATA: UserData<Shared> = UserData::new(Shared::new());
static AWAY_DATA: UserData<AtomicU32> = UserData::new(AtomicU32::new(0));

fn below_hundred(message: &u32) -> bool {
    *message < 100
}

static LISTENER_RAN: AtomicU32 = AtomicU32::new(0);
static LISTENER_SAW: AtomicU32 = AtomicU32::new(0);

// Only the kernel could do this: a user thread touching this static would fault.
fn listen(channel: ChannelRef, message: &u32) {
    assert_eq!(channel.name(), "CHANNEL");
    LISTENER_SAW.store(*message, SeqCst);
    LISTENER_RAN.fetch_add(1, SeqCst);
}

static LISTENER: Listener<u32> = Listener::new(listen);
static QUEUE: MsgQueue<u32, 1> = MsgQueue::new();
hermes::zbus_chan!(CHANNEL: u32 = 0, validator = below_hundred, observers = [&LISTENER, &QUEUE]);
hermes::zbus_chan!(SMALL: u8 = 7);
static STUCK_FULL: Subscriber<1> = Subscriber::new();
hermes::zbus_chan!(STUCK: u32 = 0, observers = [&STUCK_FULL]);
hermes::zbus_chan!(HELD: u32 = 1);
static SEMAPHORE: Semaphore = Semaphore::new(0, 1);

fn set_up() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, SeqCst) {
        return;
    }
    HOME.add_data(&HOME_DATA).unwrap();
    AWAY.add_data(&AWAY_DATA).unwrap();
    HOME_DATA.channel.store(HOME.grant_zbus(&CHANNEL).unwrap(), SeqCst);
    HOME_DATA.small.store(HOME.grant_zbus(&SMALL).unwrap(), SeqCst);
    HOME_DATA.stuck.store(HOME.grant_zbus(&STUCK).unwrap(), SeqCst);
    HOME_DATA.held.store(HOME.grant_zbus(&HELD).unwrap(), SeqCst);
    HOME_DATA.queue.store(HOME.grant_msgq(&QUEUE).unwrap(), SeqCst);
    HOME_DATA
        .semaphore
        .store(HOME.grant_semaphore(&SEMAPHORE).unwrap(), SeqCst);
    // Handles are per domain. This is all the other domain has, so the same number means something
    // else in each, and most of the first domain's numbers mean nothing here.
    assert_eq!(AWAY.grant_zbus(&SMALL), Ok(0));
}

fn ok(thread: &'static Thread) {
    thread.join();
    assert_eq!(thread.end(), Some(ThreadEnd::Exited(0)));
}

fn publish(handle: usize, value: u32, timeout_ms: usize) -> Result<(), Error> {
    user::zbus_publish(handle, &value.to_ne_bytes(), timeout_ms)
}

fn read(handle: usize, timeout_ms: usize) -> Result<u32, Error> {
    let mut bytes = [0; 4];
    user::zbus_read(handle, &mut bytes, timeout_ms)?;
    Ok(u32::from_ne_bytes(bytes))
}

fn raw_call(number: usize, handle: usize, addr: usize, len: usize, timeout: usize) -> Result<usize, Error> {
    // SAFETY: the kernel checks all of it, which is what this is here to test.
    Error::from_wire(unsafe { hermes_arch_api::syscall(number, handle, addr, len, timeout) })
}

fn publishes_and_reads() {
    let handle = HOME_DATA.channel.load(SeqCst);
    must!(publish(handle, 42, 0).is_ok());
    must!(read(handle, 0) == Ok(42));
    // Messages come back to user mode too, by a queue observing the channel.
    let mut bytes = [0; 4];
    must!(user::msgq_get(HOME_DATA.queue.load(SeqCst), &mut bytes, 0).is_ok());
    must!(u32::from_ne_bytes(bytes) == 42);
}

hermes::user_thread!(
    PUBLISHES,
    stack = 8192,
    domain = &HOME,
    priority = 5,
    publishes_and_reads
);

hermes::ktest! {
    fn a_user_thread_publishes_and_the_kernels_observers_run() {
        set_up();
        LISTENER_RAN.store(0, SeqCst);
        PUBLISHES.start();
        ok(&PUBLISHES);
        assert_eq!(LISTENER_RAN.load(SeqCst), 1);
        assert_eq!(LISTENER_SAW.load(SeqCst), 42);
        assert_eq!(CHANNEL.read(Timeout::Forever), Ok(42));
    }
}

fn validator_applies() {
    let handle = HOME_DATA.channel.load(SeqCst);
    must!(publish(handle, 7, 0).is_ok());
    let mut bytes = [0; 4];
    must!(user::msgq_get(HOME_DATA.queue.load(SeqCst), &mut bytes, 0).is_ok());
    must!(publish(handle, 100, 0) == Err(Error::Invalid));
    must!(read(handle, 0) == Ok(7));
    // A full queue doesn't stop the message, and the caller hears someone missed it.
    must!(publish(handle, 8, 0).is_ok());
    must!(publish(handle, 9, 0) == Err(Error::NoResources));
    must!(read(handle, 0) == Ok(9));
    must!(user::msgq_get(HOME_DATA.queue.load(SeqCst), &mut bytes, 0).is_ok());
    must!(u32::from_ne_bytes(bytes) == 8);
}

hermes::user_thread!(VALIDATES, stack = 8192, domain = &HOME, priority = 5, validator_applies);

hermes::ktest! {
    fn a_channels_rules_apply_to_user_mode() {
        set_up();
        VALIDATES.start();
        ok(&VALIDATES);
    }
}

fn bad_arguments_are_errors() {
    let handle = HOME_DATA.channel.load(SeqCst);
    let mut buffer = [0u8; 8];
    // Not a channel, or not this domain's.
    must!(publish(HOME_DATA.semaphore.load(SeqCst), 1, 0) == Err(Error::BadHandle));
    must!(read(HOME_DATA.queue.load(SeqCst), 0) == Err(Error::BadHandle));
    must!(publish(9999, 1, 0) == Err(Error::BadHandle));
    must!(user::sem_take(handle, 0) == Err(Error::BadHandle));
    // Wrong sizes.
    must!(user::zbus_publish(handle, &buffer[..3], 0) == Err(Error::Invalid));
    must!(user::zbus_publish(handle, &buffer[..5], 0) == Err(Error::Invalid));
    must!(user::zbus_read(handle, &mut buffer[..0], 0) == Err(Error::Invalid));
    must!(user::zbus_read(HOME_DATA.small.load(SeqCst), &mut buffer[..4], 0) == Err(Error::Invalid));
    must!(user::zbus_read(HOME_DATA.small.load(SeqCst), &mut buffer[..1], 0).is_ok());
    must!(buffer[0] == 7);
    // Memory that isn't this domain's.
    let call = |number: usize, addr: usize| raw_call(number, handle, addr, 4, 0);
    for bad in [usize::MAX - 3, core::ptr::from_ref(&*AWAY_DATA) as usize] {
        must!(call(user::sys::ZBUS_PUBLISH, bad) == Err(Error::BadAddress));
        must!(call(user::sys::ZBUS_READ, bad) == Err(Error::BadAddress));
    }
    // A buffer that begins fine, and runs off the end of what it's allowed.
    let region = HOME_DATA.region();
    must!(call(user::sys::ZBUS_PUBLISH, region.start + region.size - 2) == Err(Error::BadAddress));
    must!(call(user::sys::ZBUS_READ, region.start + region.size - 2) == Err(Error::BadAddress));
    // Readable isn't writable: the image's own text can be published from, and not read into.
    let text = bad_arguments_are_errors as *const () as usize;
    must!(call(user::sys::ZBUS_READ, text) == Err(Error::BadAddress));
}

hermes::user_thread!(
    HOSTILE,
    stack = 8192,
    domain = &HOME,
    priority = 5,
    bad_arguments_are_errors
);

hermes::ktest! {
    fn bad_handles_and_buffers_are_errors() {
        set_up();
        let before = CHANNEL.read(Timeout::Forever).unwrap();
        let published = CHANNEL.published();
        HOSTILE.start();
        ok(&HOSTILE);
        assert_eq!(CHANNEL.read(Timeout::Forever).unwrap(), before);
        assert_eq!(CHANNEL.published(), published);
    }
}

fn gets_other_domains_handle_wrong() {
    // Its only handle is 0, for the small channel, where the first domain's handle 0 is a bigger one.
    must!(user::zbus_publish(1, &[1], 0) == Err(Error::BadHandle));
    must!(user::zbus_publish(0, &[1, 2, 3, 4], 0) == Err(Error::Invalid));
    must!(user::zbus_publish(0, &[1], 0).is_ok());
}

hermes::user_thread!(
    AWAY_THREAD,
    stack = 8192,
    domain = &AWAY,
    priority = 5,
    gets_other_domains_handle_wrong
);

hermes::ktest! {
    fn handles_mean_nothing_in_another_domain() {
        set_up();
        AWAY_THREAD.start();
        ok(&AWAY_THREAD);
        assert_eq!(SMALL.read(Timeout::Forever), Ok(1));
        // The other test reads what it was first, so it goes back.
        SMALL.publish(&7, Timeout::Forever).unwrap();
    }
}

fn waits_out_a_claim() {
    let handle = HOME_DATA.held.load(SeqCst);
    must!(read(handle, 0) == Err(Error::TimedOut));
    must!(read(handle, 5) == Err(Error::TimedOut));
    must!(publish(handle, 2, 5) == Err(Error::TimedOut));
    HOME_DATA.flag.store(1, SeqCst);
    must!(read(handle, WAIT_FOREVER) == Ok(3));
}

hermes::user_thread!(WAITS, stack = 8192, domain = &HOME, priority = 5, waits_out_a_claim);

hermes::ktest! {
    fn user_mode_can_wait_for_a_channel() {
        set_up();
        let mut claim = HELD.claim(Timeout::Forever).unwrap();
        HOME_DATA.flag.store(0, SeqCst);
        WAITS.start();
        let start = now();
        while HOME_DATA.flag.load(SeqCst) == 0 {
            assert!(now() - start < millis_to_ticks(10_000));
            sleep(1);
        }
        HOME_DATA.flag.store(0, SeqCst);
        sleep(10);
        assert!(!WAITS.is_finished());
        *claim = 3;
        drop(claim);
        ok(&WAITS);
    }
}

fn blocks_holding_the_channel() {
    let handle = HOME_DATA.stuck.load(SeqCst);
    must!(publish(handle, 2, WAIT_FOREVER).is_ok());
    user::exit(1);
}

hermes::user_thread!(
    BLOCKS,
    stack = 8192,
    domain = &HOME,
    priority = 5,
    blocks_holding_the_channel
);

hermes::ktest! {
    // The thread is stopped in the kernel, holding a channel's lock and waiting for room in a queue
    // that never gets any. The channel can't be lost along with it.
    fn killing_a_thread_part_way_through_a_publish_frees_the_channel() {
        set_up();
        STUCK.publish(&1, Timeout::NoWait).unwrap();
        BLOCKS.start();
        assert!(!BLOCKS.is_finished());
        assert_eq!(STUCK.read(Timeout::NoWait), Err(ZbusError::Busy));
        BLOCKS.kill();
        assert_eq!(BLOCKS.end(), Some(ThreadEnd::Killed));
        // Its message got that far. Any bytes would do, being in a channel that can be granted.
        assert_eq!(STUCK.read(Timeout::NoWait), Ok(2));
        assert_eq!(STUCK_FULL.wait(Timeout::NoWait).unwrap(), STUCK.id());
        STUCK.publish(&3, Timeout::NoWait).unwrap();
    }
}

fn faults() {
    if ENFORCED {
        // SAFETY: it isn't, and that's the point.
        unsafe { (&raw const LISTENER_RAN).cast::<u32>().read_volatile() };
    }
    // Nothing of what this domain holds reaches a channel's statics directly.
    user::exit(0);
}

hermes::user_thread!(FAULTS, stack = 8192, domain = &HOME, priority = 5, faults);

hermes::ktest! {
    fn a_channel_itself_is_out_of_reach() {
        set_up();
        FAULTS.start();
        FAULTS.join();
        if ENFORCED {
            assert!(matches!(FAULTS.end(), Some(ThreadEnd::Faulted { .. })));
        }
    }
}

hermes::ktest_main!("zbus_user");
