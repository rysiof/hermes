//! The synchronization primitives, doing their real jobs between threads and interrupt handlers.
//!
//! Almost everything here is ordered by priority rather than by time: workers above main's run as
//! soon as they're started, and until they block, so what has happened by the time main gets back
//! is certain, however the host is loaded. Timeouts are only bounded from below, and from above
//! by something generous.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::irq;
use hermes::sync::{
    Barrier, BarrierRole, CondVar, Event, Futex, FutexError, Locked, MemSlab, MsgQueue, Mutex, MutexError, Pipe, Queue,
    RwLock, Semaphore, SpinLock, Stack, Timer, WAKE_ALL, WaitError,
};
use hermes::thread::{Thread, current_priority, sleep, yield_now};
use hermes::time::{Timeout, millis_to_ticks, now};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

// Thumb-1 is dense, and a Cortex-M0 has 16 KiB of RAM for all of this.
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 640 } else { 4096 };

/// A thread that runs whatever it's given. Declaring one per case would run out of threads, since
/// each stays allocated once it's been used.
struct Worker {
    thread: &'static Thread,
    job: &'static AtomicUsize,
}

impl Worker {
    fn run(&self, job: fn()) {
        self.job.store(job as usize, SeqCst);
        self.thread.start();
    }

    fn join(&self) {
        self.thread.join();
    }
}

macro_rules! workers {
    ($($name:ident $priority:literal),+ $(,)?) => { $(
        #[allow(non_snake_case)]
        mod $name {
            use super::*;
            pub static JOB: AtomicUsize = AtomicUsize::new(0);
            fn entry() {
                // SAFETY: `Worker::run` put a `fn()` there.
                let job: fn() = unsafe { core::mem::transmute(JOB.load(SeqCst)) };
                job();
            }
            hermes::thread!(THREAD, stack = THREAD_STACK, priority = $priority, entry);
            pub static WORKER: Worker = Worker { thread: &THREAD, job: &JOB };
        }
        use $name::WORKER as $name;
    )+ };
}

// Main is at 16, so the first lot run the moment they're started. The last two only run when main
// lets them.
workers!(P3 3, P4 4, P5 5, P6 6, P8 8, P9 9, P10 10, P20 20, P21 21);

/// Waits for something that takes other threads, or time, to come true.
fn until(mut condition: impl FnMut() -> bool) {
    let deadline = now() + millis_to_ticks(10_000);
    while !condition() {
        assert!(now() < deadline, "timed out waiting");
        sleep(1);
    }
}

/// Runs a handler for one soft interrupt, and waits for it to have run.
fn in_interrupt(handler: fn()) {
    static RAN: AtomicBool = AtomicBool::new(false);
    static HANDLER: AtomicUsize = AtomicUsize::new(0);
    fn run() {
        assert!(irq::in_isr());
        // SAFETY: `in_interrupt` put a `fn()` there.
        let handler: fn() = unsafe { core::mem::transmute(HANDLER.load(SeqCst)) };
        handler();
        RAN.store(true, SeqCst);
    }
    RAN.store(false, SeqCst);
    HANDLER.store(handler as usize, SeqCst);
    irq::connect(irq::SOFT_LINE, 1, run).unwrap();
    irq::raise_soft();
    until(|| RAN.load(SeqCst));
    irq::disconnect(irq::SOFT_LINE);
}

/// Appends a digit to a number, to record what order things happened in.
static ORDER: AtomicU32 = AtomicU32::new(0);

fn order(digit: u32) {
    ORDER.store(ORDER.load(SeqCst) * 10 + digit, SeqCst);
}

fn take_order() -> u32 {
    ORDER.swap(0, SeqCst)
}

static GO: Semaphore = Semaphore::new(0, 8);
static COUNT: AtomicU32 = AtomicU32::new(0);

// The linker decides what order cases run in, so each leaves things as it found them, and
// looks to nothing that another may or may not have done.

// ---- Spinlocks.

static SPIN: SpinLock<u32> = SpinLock::new(0);
static SPIN_ISR_RAN: AtomicBool = AtomicBool::new(false);

fn spin_isr() {
    // Taking it here would be a deadlock if the interrupt could arrive while it's held.
    *SPIN.lock() += 1;
    SPIN_ISR_RAN.store(true, SeqCst);
}

fn spin_adds() {
    for _ in 0..500 {
        let mut value = SPIN.lock();
        let seen = *value;
        // A switch here would lose updates, if a lock didn't stop that.
        for _ in 0..3 {
            core::hint::black_box(now());
        }
        *value = seen + 1;
    }
}

// ---- Priority inheritance.

static M1: Mutex = Mutex::new();
static M2: Mutex = Mutex::new();
static SAW: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

// Holds the first mutex, and waits to be told to go on.
fn chain_tail() {
    M1.lock(Timeout::Forever).unwrap();
    GO.take(Timeout::Forever).unwrap();
    SAW[0].store(current_priority() as u32, SeqCst);
    order(1);
    M1.unlock().unwrap();
    SAW[1].store(current_priority() as u32, SeqCst);
}

// Holds the second mutex, and waits for the first.
fn chain_middle() {
    M2.lock(Timeout::Forever).unwrap();
    M1.lock(Timeout::Forever).unwrap();
    order(2);
    SAW[2].store(current_priority() as u32, SeqCst);
    M1.unlock().unwrap();
    M2.unlock().unwrap();
}

fn chain_head() {
    M2.lock(Timeout::Forever).unwrap();
    order(3);
    M2.unlock().unwrap();
}

// A blocked thread that comes to inherit has to move up its wait list too.
fn holds_m2_waits_m1() {
    M2.lock(Timeout::Forever).unwrap();
    M1.lock(Timeout::Forever).unwrap();
    order(1);
    M1.unlock().unwrap();
    M2.unlock().unwrap();
}

fn waits_m1() {
    M1.lock(Timeout::Forever).unwrap();
    order(2);
    M1.unlock().unwrap();
}

fn waits_m2() {
    M2.lock(Timeout::Forever).unwrap();
    M2.unlock().unwrap();
}

fn holds_m1_until_go() {
    M1.lock(Timeout::Forever).unwrap();
    GO.take(Timeout::Forever).unwrap();
    SAW[0].store(current_priority() as u32, SeqCst);
    M1.unlock().unwrap();
}

fn tries_m1_briefly() {
    assert_eq!(
        M1.lock(Timeout::from_millis(5)),
        Err(MutexError::Wait(WaitError::TimedOut))
    );
}

fn waits_m1_forever() {
    M1.lock(Timeout::Forever).unwrap();
    M1.unlock().unwrap();
}

fn holds_both_until_go() {
    M1.lock(Timeout::Forever).unwrap();
    M2.lock(Timeout::Forever).unwrap();
    GO.take(Timeout::Forever).unwrap();
    SAW[0].store(current_priority() as u32, SeqCst);
    M1.unlock().unwrap();
    SAW[1].store(current_priority() as u32, SeqCst);
    M2.unlock().unwrap();
    SAW[2].store(current_priority() as u32, SeqCst);
}

// ---- Data with a mutex around it.

static LOCKED: Locked<u32> = Locked::new(0);

fn locked_adds() {
    for _ in 0..100 {
        let mut value = LOCKED.lock(Timeout::Forever).unwrap();
        let seen = *value;
        yield_now();
        *value = seen + 1;
    }
}

fn locked_holds_until_go() {
    let _value = LOCKED.lock(Timeout::Forever).unwrap();
    GO.take(Timeout::Forever).unwrap();
}

// ---- Futexes.

static FUTEX: Futex = Futex::new(0);
static OTHER_FUTEX: Futex = Futex::new(0);
static FUTEX_RESULT: AtomicI32 = AtomicI32::new(0);

fn futex_waits() {
    FUTEX.wait(0, Timeout::Forever).unwrap();
    COUNT.fetch_add(1, SeqCst);
}

fn futex_waits_and_records_1() {
    FUTEX.wait(0, Timeout::Forever).unwrap();
    order(1);
}

fn futex_waits_and_records_2() {
    FUTEX.wait(0, Timeout::Forever).unwrap();
    order(2);
}

fn futex_waits_and_records_3() {
    FUTEX.wait(0, Timeout::Forever).unwrap();
    order(3);
}

fn other_futex_waits() {
    OTHER_FUTEX.wait(0, Timeout::Forever).unwrap();
    COUNT.fetch_add(100, SeqCst);
}

fn futex_waits_briefly() {
    let result = FUTEX.wait(0, Timeout::from_millis(2));
    FUTEX_RESULT.store(
        if result == Err(FutexError::Wait(WaitError::TimedOut)) {
            1
        } else {
            -1
        },
        SeqCst,
    );
}

fn futex_wake_one_isr() {
    assert_eq!(FUTEX.wake(1), 1);
}

// A mutex in three states, as user mode builds one, here to have many threads hammer on it.
static FUTEX_LOCK: Futex = Futex::new(0);
static FUTEX_LOCKED_COUNT: AtomicU32 = AtomicU32::new(0);

fn futex_lock() {
    let word = FUTEX_LOCK.word();
    if word.compare_exchange(0, 1, SeqCst, SeqCst).is_ok() {
        return;
    }
    while word.swap(2, SeqCst) != 0 {
        match FUTEX_LOCK.wait(2, Timeout::Forever) {
            Ok(()) | Err(FutexError::ValueChanged) => {}
            Err(error) => panic!("{error:?}"),
        }
    }
}

fn futex_unlock() {
    if FUTEX_LOCK.word().swap(0, SeqCst) == 2 {
        FUTEX_LOCK.wake(1);
    }
}

fn futex_lock_adds() {
    for round in 0..100 {
        futex_lock();
        let seen = FUTEX_LOCKED_COUNT.load(SeqCst);
        if round % 4 == 0 {
            sleep(1);
        } else {
            yield_now();
        }
        FUTEX_LOCKED_COUNT.store(seen + 1, SeqCst);
        futex_unlock();
    }
}

// ---- Barriers.

static BARRIER: Barrier = Barrier::new(3);
static BARRIER_LAST: AtomicU32 = AtomicU32::new(0);
static ROUNDS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
static ROUND_ERRORS: AtomicU32 = AtomicU32::new(0);

fn barrier_party(me: usize) {
    for round in 1..=30 {
        ROUNDS[me].store(round, SeqCst);
        if BARRIER.wait(Timeout::Forever).unwrap() == BarrierRole::Last {
            BARRIER_LAST.fetch_add(1, SeqCst);
        }
        // Having come through, everyone must have got this far, and nobody can yet have gone on
        // to the round after next.
        for other in &ROUNDS {
            let theirs = other.load(SeqCst);
            if theirs < round || theirs > round + 1 {
                ROUND_ERRORS.fetch_add(1, SeqCst);
            }
        }
        if round % 3 == 0 {
            yield_now();
        }
    }
}

fn barrier_party_0() {
    barrier_party(0);
}

fn barrier_party_1() {
    barrier_party(1);
}

fn barrier_party_2() {
    barrier_party(2);
}

fn barrier_counts() {
    BARRIER.wait(Timeout::Forever).unwrap();
    COUNT.fetch_add(1, SeqCst);
}

static LATE_BARRIER: Barrier = Barrier::new(2);
static LATE_RESULT: AtomicU32 = AtomicU32::new(0);

fn barrier_waits_briefly() {
    let result = LATE_BARRIER.wait(Timeout::from_millis(2));
    LATE_RESULT.store(if result == Ok(BarrierRole::Waited) { 1 } else { 2 }, SeqCst);
}

// ---- Events.

static EVENT: Event = Event::new();
static SEEN: AtomicU32 = AtomicU32::new(0);

fn event_waits_any_low_bits() {
    SEEN.store(EVENT.wait_any(0b0011, Timeout::Forever).unwrap(), SeqCst);
}

fn event_waits_all_low_bits() {
    SEEN.store(EVENT.wait_all(0b0011, Timeout::Forever).unwrap(), SeqCst);
}

fn event_takes_bit_0_recording_1() {
    EVENT.take_any(1, Timeout::Forever).unwrap();
    order(1);
}

fn event_takes_bit_0_recording_2() {
    EVENT.take_any(1, Timeout::Forever).unwrap();
    order(2);
}

fn event_sees_bit_0_recording_1() {
    EVENT.wait_any(1, Timeout::Forever).unwrap();
    order(1);
}

fn event_sees_bit_0_recording_2() {
    EVENT.wait_any(1, Timeout::Forever).unwrap();
    order(2);
}

fn event_sees_bit_1_recording_3() {
    EVENT.wait_any(2, Timeout::Forever).unwrap();
    order(3);
}

fn event_post_bit_0_isr() {
    EVENT.post(1);
}

fn event_post_from_a_stream() {
    for bit in 0..8 {
        EVENT.post(1 << bit);
        yield_now();
    }
}

// ---- Condition variables.

static CV: CondVar = CondVar::new();
static CV_MUTEX: Mutex = Mutex::new();
static CV_READY: AtomicU32 = AtomicU32::new(0);

fn cv_wait_until_ready_recording(digit: u32) {
    CV_MUTEX.lock(Timeout::Forever).unwrap();
    while CV_READY.load(SeqCst) == 0 {
        CV.wait(&CV_MUTEX, Timeout::Forever).unwrap();
    }
    CV_READY.fetch_sub(1, SeqCst);
    order(digit);
    CV_MUTEX.unlock().unwrap();
}

fn cv_waits_1() {
    cv_wait_until_ready_recording(1);
}

fn cv_waits_2() {
    cv_wait_until_ready_recording(2);
}

fn cv_waits_3() {
    cv_wait_until_ready_recording(3);
}

static CV_DATA: Locked<u32> = Locked::new(0);
static CV_DATA_CHANGED: CondVar = CondVar::new();

fn cv_data_consumer() {
    let mut value = CV_DATA.lock(Timeout::Forever).unwrap();
    while *value == 0 {
        CV_DATA_CHANGED.wait_locked(&mut value, Timeout::Forever).unwrap();
    }
    *value += 1;
}

// ---- Message queues.

static QUEUE: MsgQueue<u32, 3> = MsgQueue::new();

fn msgq_get_recording_1() {
    SEEN.store(QUEUE.get(Timeout::Forever).unwrap(), SeqCst);
    order(1);
}

fn msgq_get_recording_2() {
    QUEUE.get(Timeout::Forever).unwrap();
    order(2);
}

fn msgq_put_40() {
    QUEUE.put(40, Timeout::Forever).unwrap();
    order(4);
}

fn msgq_put_50() {
    QUEUE.put(50, Timeout::Forever).unwrap();
    order(5);
}

fn msgq_put_in_isr() {
    assert_eq!(QUEUE.put(77, Timeout::NoWait), Ok(()));
}

fn msgq_get_in_isr() {
    SEEN.store(QUEUE.get(Timeout::NoWait).unwrap(), SeqCst);
}

// Several producers and consumers at once. What's checked at the end is that everything came out
// exactly once, and that each producer's messages stayed in order.
static TRAFFIC: MsgQueue<(u32, u32), 4> = MsgQueue::new();
const TRAFFIC_PER_PRODUCER: u32 = 200;
const PRODUCERS: u32 = 3;
static TRAFFIC_SUM: AtomicU32 = AtomicU32::new(0);
static TRAFFIC_LAST: [AtomicU32; PRODUCERS as usize] = [const { AtomicU32::new(0) }; PRODUCERS as usize];
static TRAFFIC_MISORDERED: AtomicU32 = AtomicU32::new(0);

fn produce(who: u32) {
    for n in 1..=TRAFFIC_PER_PRODUCER {
        TRAFFIC.put((who, n), Timeout::Forever).unwrap();
        if n % 7 == 0 {
            yield_now();
        }
    }
}

fn produce_0() {
    produce(0);
}

fn produce_1() {
    produce(1);
}

fn produce_2() {
    produce(2);
}

fn consume() {
    for n in 0.. {
        let Ok((who, value)) = TRAFFIC.get(Timeout::from_millis(200)) else {
            return;
        };
        // Only one consumer, so order at this end means order all the way through.
        if TRAFFIC_LAST[who as usize].swap(value, SeqCst) + 1 != value {
            TRAFFIC_MISORDERED.fetch_add(1, SeqCst);
        }
        TRAFFIC_SUM.fetch_add(value, SeqCst);
        if n % 11 == 0 {
            sleep(1);
        }
    }
}

// ---- Readers-writer locks.

static RW: RwLock<u32> = RwLock::new(0);

fn rw_reader_until_go() {
    let value = RW.read(Timeout::Forever).unwrap();
    COUNT.fetch_add(1, SeqCst);
    GO.take(Timeout::Forever).unwrap();
    SEEN.store(*value, SeqCst);
}

fn rw_writer_records_1() {
    let mut value = RW.write(Timeout::Forever).unwrap();
    *value += 1;
    order(1);
}

fn rw_reader_records_2() {
    let _value = RW.read(Timeout::Forever).unwrap();
    order(2);
}

fn rw_writer_gives_up() {
    assert!(RW.write(Timeout::from_millis(5)).is_err());
    order(1);
}

static RW_PAIR: RwLock<(u32, u32)> = RwLock::new((0, 0));
static RW_TORN: AtomicU32 = AtomicU32::new(0);

fn rw_pair_writes() {
    for n in 0..200 {
        let mut pair = RW_PAIR.write(Timeout::Forever).unwrap();
        pair.0 = n;
        yield_now();
        pair.1 = n;
    }
}

fn rw_pair_reads() {
    for _ in 0..200 {
        let pair = RW_PAIR.read(Timeout::Forever).unwrap();
        let first = pair.0;
        yield_now();
        if first != pair.0 || pair.0 != pair.1 {
            RW_TORN.fetch_add(1, SeqCst);
        }
    }
}

// ---- Pipes.

static PIPE: Pipe<16> = Pipe::new();
static PIPE_BAD: AtomicU32 = AtomicU32::new(0);
const STREAM: usize = 1000;

fn pipe_writes_a_stream() {
    let mut block = [0u8; 37];
    let mut sent = 0;
    while sent < STREAM {
        let len = block.len().min(STREAM - sent);
        for (offset, byte) in block[..len].iter_mut().enumerate() {
            *byte = ((sent + offset) % 251) as u8;
        }
        assert_eq!(PIPE.write(&block[..len], Timeout::Forever), Ok(len));
        sent += len;
    }
}

fn pipe_reads_a_stream() {
    let mut buffer = [0u8; 23];
    let mut received = 0;
    while received < STREAM {
        let count = PIPE.read(&mut buffer, Timeout::Forever).unwrap();
        assert!(count > 0);
        for byte in &buffer[..count] {
            if *byte != (received % 251) as u8 {
                PIPE_BAD.fetch_add(1, SeqCst);
            }
            received += 1;
        }
    }
}

fn pipe_write_in_isr() {
    assert_eq!(PIPE.write(b"xy", Timeout::NoWait), Ok(2));
}

// ---- Queues and stacks.

static FIFO: Queue<u32, 2> = Queue::new();
static LIFO: Stack<u32, 3> = Stack::new();

fn fifo_pops() {
    SEEN.store(FIFO.pop(Timeout::Forever).unwrap(), SeqCst);
}

fn fifo_push_in_isr() {
    assert_eq!(FIFO.push(55), Ok(()));
}

fn lifo_pops() {
    SEEN.store(LIFO.pop(Timeout::Forever).unwrap(), SeqCst);
}

// ---- Slabs.

struct Tracked(u32);

static TRACKED_DROPS: AtomicU32 = AtomicU32::new(0);

impl Drop for Tracked {
    fn drop(&mut self) {
        TRACKED_DROPS.fetch_add(1, SeqCst);
    }
}

static SLAB: MemSlab<Tracked, 2> = MemSlab::new();
static WORDS: MemSlab<[u32; 8], 4> = MemSlab::new();
static WORDS_BAD: AtomicU32 = AtomicU32::new(0);

fn slab_waits() {
    let block = SLAB.alloc(Tracked(9), Timeout::Forever).unwrap();
    SEEN.store(block.0, SeqCst);
    order(1);
}

fn words_churn(seed: u32) {
    for n in 0..200 {
        let value = seed + n;
        let block = WORDS.alloc([value; 8], Timeout::Forever).unwrap();
        yield_now();
        if block.iter().any(|word| *word != value) {
            WORDS_BAD.fetch_add(1, SeqCst);
        }
    }
}

fn words_churn_a() {
    words_churn(1000);
}

fn words_churn_b() {
    words_churn(2000);
}

fn words_churn_c() {
    words_churn(3000);
}

fn words_churn_d() {
    words_churn(4000);
}

fn words_churn_e() {
    words_churn(5000);
}

fn words_churn_f() {
    words_churn(6000);
}

fn slab_in_isr() {
    assert_eq!(SLAB.available(), 0);
    assert!(SLAB.alloc(Tracked(1), Timeout::NoWait).is_err());
}

// ---- Timers.

static TIMER_FIRED: AtomicU32 = AtomicU32::new(0);
static TIMER_NOT_IN_ISR: AtomicU32 = AtomicU32::new(0);
static TIMER_SEM: Semaphore = Semaphore::new(0, 100);

fn on_timer() {
    if !irq::in_isr() {
        TIMER_NOT_IN_ISR.fetch_add(1, SeqCst);
    }
    TIMER_FIRED.fetch_add(1, SeqCst);
    TIMER_SEM.give();
}

static ONE_SHOT: Timer = Timer::new(Some(on_timer));
static PERIODIC: Timer = Timer::new(Some(on_timer));
static SILENT: Timer = Timer::new(None);

fn timer_waits() {
    SEEN.store(SILENT.wait(Timeout::Forever).unwrap() + 1, SeqCst);
}

hermes::ktest! {
    fn a_spinlock_keeps_its_interrupt_handler_out() {
        irq::connect(irq::SOFT_LINE, 1, spin_isr).unwrap();
        {
            let mut value = SPIN.lock();
            *value = 10;
            irq::raise_soft();
            // Plenty of moments for it to get in, were it able to.
            for _ in 0..20_000 {
                core::hint::black_box(now());
            }
            assert!(!SPIN_ISR_RAN.load(SeqCst), "the interrupt came in with the lock held");
            assert_eq!(*value, 10);
        }
        until(|| SPIN_ISR_RAN.load(SeqCst));
        assert_eq!(*SPIN.lock(), 11);
        irq::disconnect(irq::SOFT_LINE);
    }

    fn a_spinlock_keeps_threads_apart() {
        *SPIN.lock() = 0;
        P20.run(spin_adds);
        P21.run(spin_adds);
        P20.join();
        P21.join();
        assert_eq!(*SPIN.lock(), 1000);
    }

    fn a_spinlock_restores_the_state_it_found() {
        use hermes::{Arch, Cpu};
        let outer = Cpu::irq_lock();
        drop(SPIN.lock());
        // Still masked, or this interrupt would come in.
        SPIN_ISR_RAN.store(false, SeqCst);
        irq::connect(irq::SOFT_LINE, 1, spin_isr).unwrap();
        irq::raise_soft();
        drop(SPIN.lock());
        for _ in 0..20_000 {
            core::hint::black_box(now());
        }
        let ran_while_masked = SPIN_ISR_RAN.load(SeqCst);
        Cpu::irq_unlock(outer);
        assert!(!ran_while_masked);
        until(|| SPIN_ISR_RAN.load(SeqCst));
        irq::disconnect(irq::SOFT_LINE);
    }

    fn try_lock_reports_a_held_spinlock_without_panicking() {
        let held = SPIN.lock();
        assert!(SPIN.try_lock().is_none());
        drop(held);
        assert!(SPIN.try_lock().is_some());
    }

    // verifies: HRM-MUTEX-004
    fn inheritance_goes_all_the_way_along_a_chain() {
        take_order();
        P8.run(chain_tail);
        P6.run(chain_middle);
        P4.run(chain_head);
        assert_eq!(ORDER.load(SeqCst), 0, "all should be blocked");
        GO.give();
        // The tail runs at the head's priority though the head doesn't wait for anything it holds.
        assert_eq!(SAW[0].load(SeqCst), 4, "the tail inherited through the middle");
        assert_eq!(SAW[2].load(SeqCst), 4, "the middle inherited from the head");
        P8.join();
        assert_eq!(SAW[1].load(SeqCst), 8, "the tail is back to its own");
        assert_eq!(take_order(), 123);
    }

    // verifies: HRM-MUTEX-007
    fn a_thread_that_inherits_moves_up_its_wait_list() {
        take_order();
        // Main holds the first. Below it on the list: the thread that will inherit, behind another.
        M1.lock(Timeout::Forever).unwrap();
        P10.run(holds_m2_waits_m1);
        P9.run(waits_m1);
        P4.run(waits_m2);
        M1.unlock().unwrap();
        assert_eq!(take_order(), 12, "it was boosted above the one that had been ahead of it");
    }

    // verifies: HRM-MUTEX-006
    fn a_waiter_that_gives_up_takes_its_priority_with_it() {
        P8.run(holds_m1_until_go);
        P6.run(waits_m1_forever);
        P4.run(tries_m1_briefly);
        P4.join();
        GO.give();
        assert_eq!(SAW[0].load(SeqCst), 6, "back down to the waiter still there");
        P8.join();
        P6.join();
    }

    // verifies: HRM-MUTEX-006
    fn the_last_waiter_giving_up_leaves_the_holder_its_own_priority() {
        P8.run(holds_m1_until_go);
        P4.run(tries_m1_briefly);
        P4.join();
        GO.give();
        P8.join();
        assert_eq!(SAW[0].load(SeqCst), 8);
    }

    // verifies: HRM-MUTEX-005, HRM-MUTEX-003
    fn a_release_keeps_what_the_other_mutexes_still_require() {
        P8.run(holds_both_until_go);
        P4.run(waits_m1);
        P6.run(waits_m2);
        take_order();
        GO.give();
        P8.join();
        assert_eq!(SAW[0].load(SeqCst), 4);
        assert_eq!(SAW[1].load(SeqCst), 6, "the mutex it still holds has a waiter at 6");
        assert_eq!(SAW[2].load(SeqCst), 8);
        P6.join();
        P4.join();
        take_order();
    }

    fn locked_data_is_exclusive_and_cannot_be_taken_twice() {
        {
            let mut value = LOCKED.lock(Timeout::Forever).unwrap();
            *value = 0;
            assert!(matches!(LOCKED.lock(Timeout::NoWait), Err(MutexError::Recursive)));
            assert!(matches!(LOCKED.lock(Timeout::Forever), Err(MutexError::Recursive)));
        }
        P20.run(locked_adds);
        P21.run(locked_adds);
        P20.join();
        P21.join();
        assert_eq!(*LOCKED.lock(Timeout::Forever).unwrap(), 200);
    }

    fn a_guard_lets_go_when_dropped() {
        P8.run(locked_holds_until_go);
        assert!(matches!(LOCKED.lock(Timeout::NoWait), Err(MutexError::Wait(WaitError::WouldBlock))));
        assert!(matches!(
            LOCKED.lock(Timeout::from_millis(2)),
            Err(MutexError::Wait(WaitError::TimedOut))
        ));
        GO.give();
        drop(LOCKED.lock(Timeout::NoWait).unwrap());
    }

    fn a_futex_does_not_wait_if_the_word_has_changed() {
        FUTEX.word().store(5, SeqCst);
        assert_eq!(FUTEX.wait(4, Timeout::Forever), Err(FutexError::ValueChanged));
        assert_eq!(FUTEX.wait(5, Timeout::NoWait), Err(FutexError::Wait(WaitError::WouldBlock)));
        FUTEX.word().store(0, SeqCst);
    }

    fn a_futex_wait_times_out() {
        let before = now();
        assert_eq!(FUTEX.wait(0, Timeout::from_millis(5)), Err(FutexError::Wait(WaitError::TimedOut)));
        assert!(now() - before >= millis_to_ticks(5));
        assert_eq!(FUTEX.wake(WAKE_ALL), 0, "a timed out waiter has left the queue");
    }

    fn a_futex_wake_wakes_only_as_many_as_asked_most_urgent_first() {
        take_order();
        P8.run(futex_waits_and_records_3);
        P4.run(futex_waits_and_records_1);
        P6.run(futex_waits_and_records_2);
        assert_eq!(FUTEX.wake(0), 0);
        assert_eq!(take_order(), 0);
        assert_eq!(FUTEX.wake(1), 1);
        assert_eq!(take_order(), 1);
        assert_eq!(FUTEX.wake(WAKE_ALL), 2);
        assert_eq!(take_order(), 23);
        assert_eq!(FUTEX.wake(WAKE_ALL), 0);
    }

    fn futexes_at_different_addresses_have_nothing_to_do_with_each_other() {
        COUNT.store(0, SeqCst);
        P4.run(futex_waits);
        P5.run(other_futex_waits);
        assert_eq!(OTHER_FUTEX.wake(WAKE_ALL), 1);
        assert_eq!(COUNT.load(SeqCst), 100);
        assert_eq!(FUTEX.wake(WAKE_ALL), 1);
        assert_eq!(COUNT.load(SeqCst), 101);
    }

    fn futex_queues_can_be_reused_for_any_number_of_addresses() {
        // Each of these gets a queue while it's waited on, and more of them than there are threads.
        static MANY: [Futex; 64] = [const { Futex::new(0) }; 64];
        for futex in &MANY {
            assert_eq!(futex.wait(0, Timeout::Ticks(1)), Err(FutexError::Wait(WaitError::TimedOut)));
        }
    }

    fn a_queue_with_a_waiter_is_not_reused_for_another_address() {
        static MANY: [Futex; 64] = [const { Futex::new(0) }; 64];
        COUNT.store(0, SeqCst);
        P4.run(futex_waits);
        for futex in &MANY {
            assert_eq!(futex.wait(0, Timeout::Ticks(1)), Err(FutexError::Wait(WaitError::TimedOut)));
        }
        assert_eq!(FUTEX.wake(WAKE_ALL), 1, "the waiter should still be found");
        assert_eq!(COUNT.load(SeqCst), 1);
    }

    fn a_futex_wake_works_from_an_interrupt_handler() {
        take_order();
        P4.run(futex_waits_and_records_1);
        in_interrupt(futex_wake_one_isr);
        until(|| ORDER.load(SeqCst) == 1);
        take_order();
    }

    fn a_futex_timeout_races_nothing_when_left_alone() {
        FUTEX_RESULT.store(0, SeqCst);
        P4.run(futex_waits_briefly);
        P4.join();
        assert_eq!(FUTEX_RESULT.load(SeqCst), 1);
    }

    fn a_mutex_built_on_a_futex_excludes_under_contention() {
        FUTEX_LOCKED_COUNT.store(0, SeqCst);
        P20.run(futex_lock_adds);
        P21.run(futex_lock_adds);
        P4.run(futex_lock_adds);
        P5.run(futex_lock_adds);
        P4.join();
        P5.join();
        P20.join();
        P21.join();
        assert_eq!(FUTEX_LOCKED_COUNT.load(SeqCst), 400);
        assert_eq!(FUTEX_LOCK.word().load(SeqCst), 0);
    }

    fn a_barrier_holds_everyone_until_the_last_arrives() {
        COUNT.store(0, SeqCst);
        P4.run(barrier_counts);
        P5.run(barrier_counts);
        assert_eq!(COUNT.load(SeqCst), 0, "two of three have arrived");
        assert_eq!(BARRIER.arrived(), 2);
        assert_eq!(BARRIER.wait(Timeout::Forever), Ok(BarrierRole::Last));
        assert_eq!(COUNT.load(SeqCst), 2);
        assert_eq!(BARRIER.arrived(), 0);
    }

    fn a_barrier_can_be_used_round_after_round_by_threads_in_contention() {
        ROUND_ERRORS.store(0, SeqCst);
        BARRIER_LAST.store(0, SeqCst);
        for round in &ROUNDS {
            round.store(0, SeqCst);
        }
        P20.run(barrier_party_0);
        P21.run(barrier_party_1);
        P5.run(barrier_party_2);
        P5.join();
        P20.join();
        P21.join();
        assert_eq!(ROUND_ERRORS.load(SeqCst), 0);
        assert_eq!(BARRIER_LAST.load(SeqCst), 30, "exactly one last arrival per round");
    }

    fn one_that_times_out_is_no_longer_counted() {
        assert_eq!(BARRIER.wait(Timeout::from_millis(2)), Err(WaitError::TimedOut));
        assert_eq!(BARRIER.arrived(), 0);
        assert_eq!(BARRIER.wait(Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_eq!(BARRIER.arrived(), 0);
    }

    fn a_timeout_that_loses_the_race_to_the_last_arrival_counts_as_having_met() {
        LATE_RESULT.store(0, SeqCst);
        P20.run(barrier_waits_briefly);
        until(|| LATE_BARRIER.arrived() == 1);
        // Not sleeping, so it can't run. Its timeout comes and goes, with this still running.
        let start = now();
        while now() < start + millis_to_ticks(20) {}
        assert_eq!(LATE_BARRIER.wait(Timeout::NoWait), Ok(BarrierRole::Last));
        P20.join();
        assert_eq!(LATE_RESULT.load(SeqCst), 1);
        assert_eq!(LATE_BARRIER.arrived(), 0, "and the next round starts clean");
    }

    fn an_event_wait_any_returns_what_it_saw() {
        EVENT.clear(u32::MAX);
        SEEN.store(0, SeqCst);
        P4.run(event_waits_any_low_bits);
        EVENT.post(0b1100);
        assert_eq!(SEEN.load(SeqCst), 0, "those aren't the bits it wants");
        EVENT.post(0b0010);
        assert_eq!(SEEN.load(SeqCst), 0b0010);
        assert_eq!(EVENT.bits(), 0b1110, "looking doesn't consume");
    }

    fn an_event_wait_all_waits_for_every_bit() {
        EVENT.clear(u32::MAX);
        SEEN.store(0, SeqCst);
        P4.run(event_waits_all_low_bits);
        EVENT.post(0b0001);
        assert_eq!(SEEN.load(SeqCst), 0);
        EVENT.post(0b0110);
        assert_eq!(SEEN.load(SeqCst), 0b0011);
    }

    fn event_waits_time_out_and_nowait_does_not_block() {
        EVENT.clear(u32::MAX);
        assert_eq!(EVENT.wait_any(1, Timeout::NoWait), Err(WaitError::WouldBlock));
        let before = now();
        assert_eq!(EVENT.wait_all(3, Timeout::from_millis(5)), Err(WaitError::TimedOut));
        assert!(now() - before >= millis_to_ticks(5));
        EVENT.post(1);
        assert_eq!(EVENT.wait_all(3, Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_eq!(EVENT.wait_any(0, Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_eq!(EVENT.wait_all(0, Timeout::NoWait), Err(WaitError::WouldBlock));
    }

    fn a_post_wakes_all_it_satisfies_most_urgent_first_and_nobody_else() {
        EVENT.clear(u32::MAX);
        take_order();
        P8.run(event_sees_bit_0_recording_2);
        P6.run(event_sees_bit_1_recording_3);
        P4.run(event_sees_bit_0_recording_1);
        EVENT.post(1);
        assert_eq!(take_order(), 12);
        EVENT.post(2);
        assert_eq!(take_order(), 3);
    }

    fn a_post_taken_by_one_waiter_is_not_seen_by_the_next() {
        EVENT.clear(u32::MAX);
        take_order();
        P6.run(event_takes_bit_0_recording_2);
        P4.run(event_takes_bit_0_recording_1);
        EVENT.post(1);
        assert_eq!(take_order(), 1, "only the first should have had it");
        assert_eq!(EVENT.bits(), 0);
        EVENT.post(1);
        assert_eq!(take_order(), 2);
        assert_eq!(EVENT.bits(), 0);
    }

    fn a_post_from_an_interrupt_handler_wakes_a_thread() {
        EVENT.clear(u32::MAX);
        take_order();
        P4.run(event_sees_bit_0_recording_1);
        in_interrupt(event_post_bit_0_isr);
        until(|| ORDER.load(SeqCst) == 1);
        take_order();
    }

    fn set_replaces_and_can_wake() {
        EVENT.clear(u32::MAX);
        EVENT.post(0b1111);
        EVENT.set(0b0001);
        assert_eq!(EVENT.bits(), 0b0001);
        EVENT.set_masked(0b0100, 0b0101);
        assert_eq!(EVENT.bits(), 0b0100);
        take_order();
        P4.run(event_sees_bit_1_recording_3);
        EVENT.set_masked(0b0010, 0b0010);
        assert_eq!(take_order(), 3);
        P6.run(event_sees_bit_0_recording_1);
        EVENT.set(0b0001);
        assert_eq!(take_order(), 1);
    }

    fn no_event_taken_in_a_stream_is_lost() {
        EVENT.clear(u32::MAX);
        P20.run(event_post_from_a_stream);
        let mut seen = 0;
        while seen != 0xff {
            let bits = EVENT.take_any(0xff, Timeout::from_millis(5000)).unwrap();
            assert_eq!(seen & bits, 0, "a bit came through twice");
            seen |= bits;
        }
        P20.join();
        assert_eq!(EVENT.bits(), 0);
    }

    fn a_notify_wakes_one_most_urgent_first_and_notify_all_the_rest() {
        take_order();
        CV_READY.store(0, SeqCst);
        P8.run(cv_waits_3);
        P4.run(cv_waits_1);
        P6.run(cv_waits_2);
        CV.notify_one();
        assert_eq!(take_order(), 0, "the condition isn't true, so it went back to waiting");
        CV_READY.store(1, SeqCst);
        CV.notify_one();
        assert_eq!(take_order(), 1, "and it's still the most urgent");
        CV.notify_all();
        assert_eq!(take_order(), 0, "the others find nothing for them");
        CV_READY.store(2, SeqCst);
        CV.notify_all();
        assert_eq!(take_order(), 23);
        assert_eq!(CV_READY.load(SeqCst), 0);
        CV.notify_all();
        assert_eq!(take_order(), 0);
    }

    fn a_condvar_lets_the_mutex_go_while_waiting_and_has_it_back_after() {
        P4.run(cv_waits_1);
        CV_MUTEX.lock(Timeout::NoWait).expect("the waiter should have let it go");
        CV_READY.store(1, SeqCst);
        CV.notify_one();
        assert_eq!(ORDER.load(SeqCst), 0, "the waiter needs the mutex, which main still holds");
        CV_MUTEX.unlock().unwrap();
        assert_eq!(take_order(), 1);
    }

    fn a_condvar_timeout_returns_with_the_mutex() {
        CV_MUTEX.lock(Timeout::Forever).unwrap();
        assert_eq!(
            CV.wait(&CV_MUTEX, Timeout::from_millis(2)),
            Err(MutexError::Wait(WaitError::TimedOut))
        );
        // It's held, so this adds to the depth, and these two unlocks are both good.
        CV_MUTEX.lock(Timeout::NoWait).unwrap();
        CV_MUTEX.unlock().unwrap();
        CV_MUTEX.unlock().unwrap();
        assert_eq!(CV_MUTEX.unlock(), Err(MutexError::NotOwner));
    }

    fn a_condvar_refuses_a_mutex_it_could_not_let_go_of() {
        assert_eq!(CV.wait(&CV_MUTEX, Timeout::NoWait), Err(MutexError::NotOwner));
        CV_MUTEX.lock(Timeout::Forever).unwrap();
        CV_MUTEX.lock(Timeout::Forever).unwrap();
        assert_eq!(CV.wait(&CV_MUTEX, Timeout::Forever), Err(MutexError::Recursive));
        CV_MUTEX.unlock().unwrap();
        CV_MUTEX.unlock().unwrap();
    }

    fn a_condvar_works_with_locked_data() {
        *CV_DATA.lock(Timeout::Forever).unwrap() = 0;
        P4.run(cv_data_consumer);
        {
            let mut value = CV_DATA.lock(Timeout::NoWait).unwrap();
            *value = 41;
        }
        CV_DATA_CHANGED.notify_one();
        assert_eq!(*CV_DATA.lock(Timeout::NoWait).unwrap(), 42);
        let mut value = CV_DATA.lock(Timeout::NoWait).unwrap();
        assert_eq!(
            CV_DATA_CHANGED.wait_locked(&mut value, Timeout::from_millis(2)),
            Err(WaitError::TimedOut)
        );
        assert_eq!(*value, 42);
    }

    fn a_message_queue_is_first_in_first_out_up_to_its_capacity() {
        assert_eq!(QUEUE.capacity(), 3);
        assert_eq!(QUEUE.get(Timeout::NoWait), Err(WaitError::WouldBlock));
        for n in 1..=3 {
            QUEUE.put(n, Timeout::NoWait).unwrap();
        }
        assert_eq!(QUEUE.len(), 3);
        assert_eq!(QUEUE.put(4, Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_eq!(QUEUE.put(4, Timeout::from_millis(2)), Err(WaitError::TimedOut));
        assert_eq!(QUEUE.peek(), Some(1));
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(1));
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(2));
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(3), "the timed out message never went in");
        assert_eq!(QUEUE.get(Timeout::from_millis(2)), Err(WaitError::TimedOut));
        assert!(QUEUE.is_empty());
    }

    fn a_message_goes_straight_to_the_most_urgent_reader() {
        take_order();
        SEEN.store(0, SeqCst);
        P6.run(msgq_get_recording_2);
        P4.run(msgq_get_recording_1);
        QUEUE.put(21, Timeout::NoWait).unwrap();
        assert_eq!(take_order(), 1);
        assert_eq!(SEEN.load(SeqCst), 21);
        assert!(QUEUE.is_empty());
        QUEUE.put(22, Timeout::NoWait).unwrap();
        assert_eq!(take_order(), 2);
        assert!(QUEUE.is_empty(), "it was handed over rather than queued");
    }

    fn a_reader_that_timed_out_is_not_given_a_message() {
        assert_eq!(QUEUE.get(Timeout::from_millis(2)), Err(WaitError::TimedOut));
        QUEUE.put(5, Timeout::NoWait).unwrap();
        assert_eq!(QUEUE.len(), 1);
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(5));
    }

    fn writers_get_in_when_room_appears_in_the_order_of_their_urgency() {
        take_order();
        for n in 1..=3 {
            QUEUE.put(n, Timeout::NoWait).unwrap();
        }
        P6.run(msgq_put_50);
        P4.run(msgq_put_40);
        assert_eq!(take_order(), 0, "the queue is full");
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(1));
        assert_eq!(take_order(), 4, "the most urgent writer's message has gone in");
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(2));
        assert_eq!(take_order(), 5);
        for expected in [3, 40, 50] {
            assert_eq!(QUEUE.get(Timeout::NoWait), Ok(expected));
        }
    }

    fn purging_a_message_queue_lets_waiting_writers_in() {
        take_order();
        for n in 1..=3 {
            QUEUE.put(n, Timeout::NoWait).unwrap();
        }
        P4.run(msgq_put_40);
        QUEUE.purge();
        assert_eq!(take_order(), 4);
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(40));
        assert!(QUEUE.is_empty());
    }

    fn a_message_queue_works_from_an_interrupt_handler() {
        take_order();
        SEEN.store(0, SeqCst);
        P4.run(msgq_get_recording_1);
        in_interrupt(msgq_put_in_isr);
        until(|| ORDER.load(SeqCst) == 1);
        take_order();
        assert_eq!(SEEN.load(SeqCst), 77);
        QUEUE.put(33, Timeout::NoWait).unwrap();
        in_interrupt(msgq_get_in_isr);
        assert_eq!(SEEN.load(SeqCst), 33);
    }

    fn messages_all_arrive_once_and_in_order_under_contention() {
        P20.run(consume);
        P5.run(produce_0);
        P6.run(produce_1);
        P21.run(produce_2);
        P5.join();
        P6.join();
        P21.join();
        P20.join();
        assert_eq!(TRAFFIC_MISORDERED.load(SeqCst), 0);
        let each = TRAFFIC_PER_PRODUCER * (TRAFFIC_PER_PRODUCER + 1) / 2;
        assert_eq!(TRAFFIC_SUM.load(SeqCst), PRODUCERS * each);
    }

    fn readers_share_a_lock_and_a_writer_waits_for_them() {
        take_order();
        COUNT.store(0, SeqCst);
        let before = *RW.read(Timeout::NoWait).unwrap();
        P4.run(rw_reader_until_go);
        P5.run(rw_reader_until_go);
        assert_eq!(COUNT.load(SeqCst), 2, "both should be in");
        P6.run(rw_writer_records_1);
        assert_eq!(take_order(), 0, "not with readers there");
        GO.give();
        assert_eq!(take_order(), 0, "one reader is still in");
        GO.give();
        P6.join();
        assert_eq!(take_order(), 1);
        assert_eq!(*RW.read(Timeout::NoWait).unwrap(), before + 1);
    }

    fn a_waiting_writer_goes_before_readers_who_came_after_it() {
        take_order();
        P4.run(rw_reader_until_go);
        P8.run(rw_writer_records_1);
        P6.run(rw_reader_records_2);
        assert!(RW.read(Timeout::NoWait).is_err(), "new readers wait behind a writer");
        GO.give();
        P8.join();
        P6.join();
        assert_eq!(take_order(), 12);
    }

    fn a_writer_giving_up_lets_in_the_readers_behind_it() {
        take_order();
        P4.run(rw_reader_until_go);
        P6.run(rw_writer_gives_up);
        P8.run(rw_reader_records_2);
        P6.join();
        P8.join();
        // The first reader still has the lock, and they've all got through.
        assert_eq!(take_order(), 12);
        GO.give();
        P4.join();
    }

    fn a_write_lock_keeps_everyone_out() {
        let value = RW.write(Timeout::NoWait).unwrap();
        assert!(RW.read(Timeout::NoWait).is_err());
        assert!(RW.write(Timeout::NoWait).is_err());
        assert!(RW.read(Timeout::from_millis(2)).is_err());
        drop(value);
        drop(RW.write(Timeout::NoWait).unwrap());
        drop(RW.read(Timeout::NoWait).unwrap());
    }

    fn nobody_reads_a_half_finished_write() {
        P20.run(rw_pair_writes);
        P21.run(rw_pair_reads);
        P9.run(rw_pair_reads);
        P9.join();
        P20.join();
        P21.join();
        assert_eq!(RW_TORN.load(SeqCst), 0);
    }

    fn a_pipe_carries_a_stream_bigger_than_itself_intact() {
        P20.run(pipe_writes_a_stream);
        P21.run(pipe_reads_a_stream);
        P20.join();
        P21.join();
        assert_eq!(PIPE_BAD.load(SeqCst), 0);
        assert!(PIPE.is_empty());
    }

    fn the_same_with_the_reader_more_urgent() {
        P4.run(pipe_reads_a_stream);
        P20.run(pipe_writes_a_stream);
        P4.join();
        P20.join();
        assert_eq!(PIPE_BAD.load(SeqCst), 0);
    }

    fn a_pipe_reports_how_much_it_managed() {
        let mut out = [0u8; 8];
        assert_eq!(PIPE.read(&mut out, Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_eq!(PIPE.read(&mut out, Timeout::from_millis(2)), Err(WaitError::TimedOut));
        assert_eq!(PIPE.read(&mut [], Timeout::Forever), Ok(0));
        assert_eq!(PIPE.write(&[7; 20], Timeout::NoWait), Ok(16), "as much as fits");
        assert_eq!(PIPE.write(&[7; 4], Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_eq!(PIPE.write(&[7; 4], Timeout::from_millis(2)), Err(WaitError::TimedOut));
        assert_eq!(PIPE.write(&[], Timeout::NoWait), Ok(0));
        assert_eq!(PIPE.len(), 16);
        assert_eq!(PIPE.read(&mut out, Timeout::NoWait), Ok(8));
        PIPE.reset();
        assert!(PIPE.is_empty());
        in_interrupt(pipe_write_in_isr);
        assert_eq!(PIPE.read(&mut out, Timeout::NoWait), Ok(2));
        assert_eq!(&out[..2], b"xy");
    }

    fn a_queue_is_first_in_first_out_and_gives_back_what_does_not_fit() {
        assert_eq!(FIFO.push(1), Ok(()));
        assert_eq!(FIFO.push(2), Ok(()));
        assert_eq!(FIFO.push(3), Err(3));
        assert_eq!(FIFO.len(), 2);
        assert_eq!(FIFO.pop(Timeout::NoWait), Ok(1));
        assert_eq!(FIFO.pop(Timeout::NoWait), Ok(2));
        assert_eq!(FIFO.pop(Timeout::from_millis(2)), Err(WaitError::TimedOut));
    }

    fn an_interrupt_handler_can_hand_a_thread_something_through_a_queue() {
        SEEN.store(0, SeqCst);
        P4.run(fifo_pops);
        in_interrupt(fifo_push_in_isr);
        until(|| SEEN.load(SeqCst) == 55);
        assert!(FIFO.is_empty(), "it went straight to the waiting thread");
    }

    fn a_stack_is_last_in_first_out() {
        for n in 1..=3 {
            assert_eq!(LIFO.push(n), Ok(()));
        }
        assert_eq!(LIFO.push(4), Err(4));
        assert_eq!(LIFO.len(), 3);
        assert_eq!(LIFO.pop(Timeout::NoWait), Ok(3));
        assert_eq!(LIFO.pop(Timeout::NoWait), Ok(2));
        assert_eq!(LIFO.push(5), Ok(()));
        assert_eq!(LIFO.pop(Timeout::NoWait), Ok(5));
        assert_eq!(LIFO.pop(Timeout::NoWait), Ok(1));
        assert_eq!(LIFO.pop(Timeout::from_millis(2)), Err(WaitError::TimedOut));
        assert!(LIFO.is_empty());
    }

    fn a_waiting_thread_gets_what_is_pushed_on_a_stack() {
        SEEN.store(0, SeqCst);
        P4.run(lifo_pops);
        assert_eq!(LIFO.push(66), Ok(()));
        assert_eq!(SEEN.load(SeqCst), 66);
        assert!(LIFO.is_empty());
    }

    fn a_slab_hands_out_each_block_once_and_runs_drop_on_return() {
        TRACKED_DROPS.store(0, SeqCst);
        assert_eq!(SLAB.available(), 2);
        let first = SLAB.alloc(Tracked(1), Timeout::NoWait).unwrap();
        let second = SLAB.alloc(Tracked(2), Timeout::NoWait).unwrap();
        assert_eq!(SLAB.available(), 0);
        assert_eq!(first.0, 1);
        assert_eq!(second.0, 2);
        let refused = SLAB.alloc(Tracked(3), Timeout::NoWait);
        assert!(refused.is_err());
        assert_eq!(TRACKED_DROPS.load(SeqCst), 1, "what didn't go in was dropped");
        assert!(SLAB.alloc(Tracked(3), Timeout::from_millis(2)).is_err());
        drop(first);
        assert_eq!(TRACKED_DROPS.load(SeqCst), 3);
        assert_eq!(SLAB.available(), 1);
        drop(second);
        assert_eq!(SLAB.available(), 2);
    }

    fn a_freed_block_goes_straight_to_a_thread_waiting_for_one() {
        take_order();
        SEEN.store(0, SeqCst);
        let first = SLAB.alloc(Tracked(1), Timeout::NoWait).unwrap();
        let second = SLAB.alloc(Tracked(2), Timeout::NoWait).unwrap();
        P4.run(slab_waits);
        assert_eq!(take_order(), 0);
        in_interrupt(slab_in_isr);
        drop(first);
        assert_eq!(take_order(), 1);
        assert_eq!(SEEN.load(SeqCst), 9);
        assert_eq!(second.0, 2);
        drop(second);
        assert_eq!(SLAB.available(), 2);
    }

    fn slab_blocks_stay_separate_under_contention() {
        // More threads than blocks, so some are always waiting.
        P20.run(words_churn_a);
        P21.run(words_churn_b);
        P3.run(words_churn_c);
        P4.run(words_churn_d);
        P5.run(words_churn_e);
        P6.run(words_churn_f);
        P3.join();
        P4.join();
        P5.join();
        P6.join();
        P20.join();
        P21.join();
        assert_eq!(WORDS_BAD.load(SeqCst), 0);
        assert_eq!(WORDS.available(), 4);
    }

    // verifies: HRM-TIME-004
    fn a_one_shot_timer_fires_once_in_an_interrupt_after_its_delay() {
        TIMER_FIRED.store(0, SeqCst);
        while TIMER_SEM.take(Timeout::NoWait).is_ok() {}
        let before = now();
        ONE_SHOT.start(5, 0).unwrap();
        assert!(ONE_SHOT.is_running());
        TIMER_SEM.take(Timeout::from_millis(5000)).unwrap();
        assert!(now() - before >= millis_to_ticks(5));
        assert!(!ONE_SHOT.is_running());
        assert_eq!(ONE_SHOT.status(), 1);
        assert_eq!(ONE_SHOT.status(), 0, "asking resets it");
        sleep(10);
        assert_eq!(TIMER_FIRED.load(SeqCst), 1);
        assert_eq!(TIMER_NOT_IN_ISR.load(SeqCst), 0);
    }

    // verifies: HRM-TIME-004
    fn a_periodic_timer_keeps_going_until_stopped() {
        TIMER_FIRED.store(0, SeqCst);
        while TIMER_SEM.take(Timeout::NoWait).is_ok() {}
        let before = now();
        PERIODIC.start(1, 2).unwrap();
        for _ in 0..5 {
            TIMER_SEM.take(Timeout::from_millis(5000)).unwrap();
        }
        // Four periods after the first expiry at the earliest.
        assert!(now() - before >= millis_to_ticks(9));
        PERIODIC.stop();
        assert!(!PERIODIC.is_running());
        let fired = TIMER_FIRED.load(SeqCst);
        sleep(10);
        assert_eq!(TIMER_FIRED.load(SeqCst), fired, "it fired after being stopped");
        assert_eq!(PERIODIC.status(), 0);
    }

    // verifies: HRM-TIME-004
    fn a_timer_restarted_before_it_fires_only_fires_for_the_new_delay() {
        TIMER_FIRED.store(0, SeqCst);
        while TIMER_SEM.take(Timeout::NoWait).is_ok() {}
        ONE_SHOT.start(1000, 0).unwrap();
        ONE_SHOT.start(2, 0).unwrap();
        TIMER_SEM.take(Timeout::from_millis(500)).unwrap();
        assert_eq!(TIMER_FIRED.load(SeqCst), 1);
    }

    fn a_thread_can_wait_for_a_timer() {
        SILENT.stop();
        assert_eq!(SILENT.wait(Timeout::Forever), Ok(0), "not running, so nothing to wait for");
        SILENT.start(2, 0).unwrap();
        assert_eq!(SILENT.wait(Timeout::Forever), Ok(1));
        assert_eq!(SILENT.status(), 0);
        SILENT.start(5000, 0).unwrap();
        assert_eq!(SILENT.wait(Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_eq!(SILENT.wait(Timeout::from_millis(1)), Err(WaitError::TimedOut));
        // Stopping lets a waiter go, and it's told that no expiry was what ended the wait.
        SEEN.store(0, SeqCst);
        P4.run(timer_waits);
        SILENT.stop();
        assert_eq!(SEEN.load(SeqCst), 1);
    }

    fn a_timer_wait_sees_expiries_it_did_not_wait_for() {
        SILENT.start(1, 1).unwrap();
        sleep(10);
        assert!(SILENT.wait(Timeout::NoWait).unwrap() >= 5);
        SILENT.stop();
    }
}

hermes::ktest_main!("sync_primitives");
