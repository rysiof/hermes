//! Several CPUs, really at once, under QEMU with one host thread per CPU: `-accel tcg,thread=multi`.
//! None of these can pass with one CPU taking turns, and most would hang rather than fail, which
//! is what the runner's timeout is for. Nothing here goes by how long anything takes, only by what's
//! been seen to happen. That's all there is to go on, as the host may stop any CPU at any time.
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use hermes::smp::{ALL_CPUS, cpu_bit, current_cpu, online_cpus};
use hermes::sync::{Barrier, Locked, MsgQueue, Mutex, Semaphore, SpinLock};
use hermes::thread::{ThreadEnd, ThreadStatus, set_current_cpu_mask, sleep, yield_now};
use hermes::time::{Timeout, now};
use hermes::workq::Work;
use hermes::{Arch, Cpu};

const CPUS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;
const THREAD_STACK: usize = 8192;

/// A word only ever changed under a lock, by separate reads and writes: lost updates show up.
struct Plain(UnsafeCell<u64>);

// SAFETY: the tests only use one of these under a lock.
unsafe impl Sync for Plain {}

impl Plain {
    const fn new() -> Self {
        Self(UnsafeCell::new(0))
    }

    fn add_one(&self) {
        let word = self.0.get();
        // SAFETY: under a lock, as above. Volatile, so that it's two accesses however it's compiled.
        unsafe { word.write_volatile(word.read_volatile() + 1) };
    }

    fn get(&self) -> u64 {
        // SAFETY: under a lock, or after everyone has finished.
        unsafe { self.0.get().read_volatile() }
    }

    fn clear(&self) {
        // SAFETY: as for `get`.
        unsafe { self.0.get().write_volatile(0) };
    }
}

/// Waits without going anywhere: there's no lock, no block and no yield here, so this needs
/// whatever it's waiting for to be happening elsewhere, or for an interrupt to have made it so.
fn spin_until(mut condition: impl FnMut() -> bool) {
    while !condition() {
        core::hint::spin_loop();
    }
}

fn wait_for_all(workers: &[&'static hermes::thread::Thread]) {
    for worker in workers {
        worker.join();
    }
}

// Everything comes up.

hermes::ktest! {
    fn every_cpu_is_online() {
        assert_eq!(online_cpus(), CPUS);
    }
}

// Being at the same time. With interrupts masked nothing can take the CPU, so anything else that's
// seen to change while they stay masked is on another CPU, right then.

static PROGRESS: [AtomicU64; CPUS] = [const { AtomicU64::new(0) }; CPUS];
static RING_DONE: AtomicUsize = AtomicUsize::new(0);
static RING_NEXT: AtomicUsize = AtomicUsize::new(0);

fn watch_the_others() {
    let me = RING_NEXT.fetch_add(1, SeqCst);
    let key = Cpu::irq_lock();
    let start: [u64; CPUS] = core::array::from_fn(|cpu| PROGRESS[cpu].load(SeqCst));
    let mut seen = [false; CPUS];
    seen[me] = true;
    while !seen.iter().all(|s| *s) {
        PROGRESS[me].fetch_add(1, SeqCst);
        for (other, was) in start.iter().enumerate() {
            // Two: one could have happened on the way past, before anything here was masked.
            if PROGRESS[other].load(SeqCst) >= *was + 2 {
                seen[other] = true;
            }
        }
        core::hint::spin_loop();
    }
    // It keeps going for the others, and stops when they've all seen everyone.
    let done = RING_DONE.fetch_add(1, SeqCst) + 1;
    while RING_DONE.load(SeqCst) < CPUS {
        PROGRESS[me].fetch_add(1, SeqCst);
        core::hint::spin_loop();
    }
    let _ = done;
    Cpu::irq_unlock(key);
}

hermes::thread!(RING_0, stack = THREAD_STACK, priority = 5, watch_the_others);
hermes::thread!(RING_1, stack = THREAD_STACK, priority = 5, watch_the_others);
hermes::thread!(RING_2, stack = THREAD_STACK, priority = 5, watch_the_others);

static SEEN_CPUS: AtomicU32 = AtomicU32::new(0);
static ARRIVED: AtomicUsize = AtomicUsize::new(0);

fn arrive_and_wait() {
    SEEN_CPUS.fetch_or(1 << current_cpu(), SeqCst);
    ARRIVED.fetch_add(1, SeqCst);
    spin_until(|| ARRIVED.load(SeqCst) >= CPUS);
}

hermes::thread!(MEET_0, stack = THREAD_STACK, priority = 5, arrive_and_wait);
hermes::thread!(MEET_1, stack = THREAD_STACK, priority = 5, arrive_and_wait);
hermes::thread!(MEET_2, stack = THREAD_STACK, priority = 5, arrive_and_wait);

hermes::ktest! {
    fn threads_spread_out_over_every_cpu() {
        ARRIVED.store(0, SeqCst);
        SEEN_CPUS.store(0, SeqCst);
        MEET_0.start();
        MEET_1.start();
        MEET_2.start();
        arrive_and_wait();
        assert_eq!(SEEN_CPUS.load(SeqCst).count_ones() as usize, CPUS);
        wait_for_all(&[&MEET_0, &MEET_1, &MEET_2]);
    }

    fn threads_run_at_the_same_instant() {
        RING_NEXT.store(0, SeqCst);
        RING_DONE.store(0, SeqCst);
        RING_0.start();
        RING_1.start();
        RING_2.start();
        watch_the_others();
        wait_for_all(&[&RING_0, &RING_1, &RING_2]);
    }
}

// Locks, as what makes all that safe.

const SPIN_ROUNDS: u64 = 200_000;
static SPIN: SpinLock<u64> = SpinLock::new(0);
static SPIN_TRIES: SpinLock<u64> = SpinLock::new(0);

fn hammer_spin() {
    for round in 0..SPIN_ROUNDS {
        let mut guard = SPIN.lock();
        // SAFETY: it's a plain u64, whose address is held by the guard throughout.
        unsafe {
            let word = &raw mut *guard;
            word.write_volatile(word.read_volatile() + 1);
        }
        drop(guard);
        if round % 8 == 0 {
            // Mostly finds it free, and has to keep the count right either way.
            loop {
                if let Some(mut guard) = SPIN_TRIES.try_lock() {
                    *guard += 1;
                    break;
                }
            }
        }
    }
}

hermes::thread!(SPIN_0, stack = THREAD_STACK, priority = 5, hammer_spin);
hermes::thread!(SPIN_1, stack = THREAD_STACK, priority = 5, hammer_spin);
hermes::thread!(SPIN_2, stack = THREAD_STACK, priority = 5, hammer_spin);
hermes::thread!(SPIN_3, stack = THREAD_STACK, priority = 5, hammer_spin);

static MUTEX: Mutex = Mutex::new();
static UNDER_MUTEX: Plain = Plain::new();
const MUTEX_ROUNDS: u64 = 20_000;

fn hammer_mutex() {
    for round in 0..MUTEX_ROUNDS {
        MUTEX.lock(Timeout::Forever).unwrap();
        UNDER_MUTEX.add_one();
        if round % 64 == 0 {
            // Holding it across being off the CPU altogether, which has the others block.
            yield_now();
        }
        MUTEX.unlock().unwrap();
    }
}

hermes::thread!(MUTEX_0, stack = THREAD_STACK, priority = 5, hammer_mutex);
hermes::thread!(MUTEX_1, stack = THREAD_STACK, priority = 6, hammer_mutex);
hermes::thread!(MUTEX_2, stack = THREAD_STACK, priority = 7, hammer_mutex);
hermes::thread!(MUTEX_3, stack = THREAD_STACK, priority = 8, hammer_mutex);

static LOCKED: Locked<u64> = Locked::new(0);

fn hammer_locked() {
    for _ in 0..MUTEX_ROUNDS {
        *LOCKED.lock(Timeout::Forever).unwrap() += 1;
    }
}

hermes::thread!(LOCKED_0, stack = THREAD_STACK, priority = 5, hammer_locked);
hermes::thread!(LOCKED_1, stack = THREAD_STACK, priority = 5, hammer_locked);
hermes::thread!(LOCKED_2, stack = THREAD_STACK, priority = 5, hammer_locked);

// What goes in comes out, once, however many are at each end.
const ITEMS: u64 = 20_000;
static ITEMS_AVAILABLE: Semaphore = Semaphore::new(0, u32::MAX);
static ITEMS_TAKEN: AtomicU64 = AtomicU64::new(0);

fn produce() {
    for _ in 0..ITEMS {
        ITEMS_AVAILABLE.give();
    }
}

fn consume() {
    for _ in 0..ITEMS {
        ITEMS_AVAILABLE.take(Timeout::Forever).unwrap();
        ITEMS_TAKEN.fetch_add(1, SeqCst);
    }
}

hermes::thread!(PRODUCER_0, stack = THREAD_STACK, priority = 6, produce);
hermes::thread!(PRODUCER_1, stack = THREAD_STACK, priority = 6, produce);
hermes::thread!(CONSUMER_0, stack = THREAD_STACK, priority = 5, consume);
hermes::thread!(CONSUMER_1, stack = THREAD_STACK, priority = 5, consume);

static QUEUE: MsgQueue<u64, 8> = MsgQueue::new();
static QUEUE_SUM: AtomicU64 = AtomicU64::new(0);
const MESSAGES: u64 = 10_000;

fn send_messages() {
    for value in 1..=MESSAGES {
        QUEUE.put(value, Timeout::Forever).unwrap();
    }
}

fn receive_messages() {
    for _ in 0..MESSAGES {
        QUEUE_SUM.fetch_add(QUEUE.get(Timeout::Forever).unwrap(), SeqCst);
    }
}

hermes::thread!(SENDER_0, stack = THREAD_STACK, priority = 6, send_messages);
hermes::thread!(SENDER_1, stack = THREAD_STACK, priority = 6, send_messages);
hermes::thread!(RECEIVER_0, stack = THREAD_STACK, priority = 6, receive_messages);
hermes::thread!(RECEIVER_1, stack = THREAD_STACK, priority = 6, receive_messages);

static BARRIER: Barrier = Barrier::new(CPUS as u32);
static ROUNDS_IN: [AtomicU32; CPUS] = [const { AtomicU32::new(0) }; CPUS];
static BARRIER_NEXT: AtomicUsize = AtomicUsize::new(0);
const BARRIER_ROUNDS: u32 = 2_000;

fn meet_at_barrier() {
    let me = BARRIER_NEXT.fetch_add(1, SeqCst);
    for round in 0..BARRIER_ROUNDS {
        for other in &ROUNDS_IN {
            assert!(other.load(SeqCst) >= round, "someone's a round behind");
        }
        ROUNDS_IN[me].store(round + 1, SeqCst);
        BARRIER.wait(Timeout::Forever).unwrap();
    }
}

hermes::thread!(BARRIER_0, stack = THREAD_STACK, priority = 5, meet_at_barrier);
hermes::thread!(BARRIER_1, stack = THREAD_STACK, priority = 5, meet_at_barrier);
hermes::thread!(BARRIER_2, stack = THREAD_STACK, priority = 5, meet_at_barrier);

hermes::ktest! {
    fn a_spinlock_keeps_a_count_exact() {
        SPIN_0.start();
        SPIN_1.start();
        SPIN_2.start();
        SPIN_3.start();
        wait_for_all(&[&SPIN_0, &SPIN_1, &SPIN_2, &SPIN_3]);
        assert_eq!(*SPIN.lock(), 4 * SPIN_ROUNDS);
        assert_eq!(*SPIN_TRIES.lock(), 4 * SPIN_ROUNDS.div_ceil(8));
    }

    fn a_mutex_keeps_a_count_exact() {
        UNDER_MUTEX.clear();
        MUTEX_0.start();
        MUTEX_1.start();
        MUTEX_2.start();
        MUTEX_3.start();
        wait_for_all(&[&MUTEX_0, &MUTEX_1, &MUTEX_2, &MUTEX_3]);
        assert_eq!(UNDER_MUTEX.get(), 4 * MUTEX_ROUNDS);
    }

    fn locked_keeps_a_count_exact() {
        LOCKED_0.start();
        LOCKED_1.start();
        LOCKED_2.start();
        wait_for_all(&[&LOCKED_0, &LOCKED_1, &LOCKED_2]);
        assert_eq!(*LOCKED.lock(Timeout::Forever).unwrap(), 3 * MUTEX_ROUNDS);
    }

    fn a_semaphore_loses_nothing_between_cpus() {
        CONSUMER_0.start();
        CONSUMER_1.start();
        PRODUCER_0.start();
        PRODUCER_1.start();
        wait_for_all(&[&PRODUCER_0, &PRODUCER_1, &CONSUMER_0, &CONSUMER_1]);
        assert_eq!(ITEMS_TAKEN.load(SeqCst), 2 * ITEMS);
        assert_eq!(ITEMS_AVAILABLE.count(), 0);
    }

    fn a_queue_loses_nothing_between_cpus() {
        RECEIVER_0.start();
        RECEIVER_1.start();
        SENDER_0.start();
        SENDER_1.start();
        wait_for_all(&[&SENDER_0, &SENDER_1, &RECEIVER_0, &RECEIVER_1]);
        assert_eq!(QUEUE_SUM.load(SeqCst), 2 * (MESSAGES * (MESSAGES + 1) / 2));
    }

    fn a_barrier_holds_everyone_until_the_last() {
        BARRIER_0.start();
        BARRIER_1.start();
        BARRIER_2.start();
        meet_at_barrier();
        wait_for_all(&[&BARRIER_0, &BARRIER_1, &BARRIER_2]);
    }
}

// Where threads run: only where they're told, and anywhere they can, when they've not been told.

fn back_to_any_cpu() {
    set_current_cpu_mask(ALL_CPUS);
}

static WANDERER_LAST: AtomicUsize = AtomicUsize::new(usize::MAX);
static WANDERER_STOP: AtomicBool = AtomicBool::new(false);
static WANDERER_MOVES: AtomicU32 = AtomicU32::new(0);
static PUSHED: AtomicBool = AtomicBool::new(false);

fn wander() {
    while !WANDERER_STOP.load(SeqCst) {
        let cpu = current_cpu();
        if WANDERER_LAST.swap(cpu, SeqCst) != cpu {
            WANDERER_MOVES.fetch_add(1, SeqCst);
        }
    }
}

fn push_off_the_cpu() {
    // Pinned to where it found the other, and more urgent, so the other has to go. It's still ready,
    // nobody's blocked, and no CPU that's idle has any reason to wake up but being told.
    let here = current_cpu();
    spin_until(|| WANDERER_LAST.load(SeqCst) != here);
    PUSHED.store(true, SeqCst);
}

hermes::thread!(WANDERER, stack = THREAD_STACK, priority = 10, wander);
hermes::thread!(PUSHER, stack = THREAD_STACK, priority = 3, push_off_the_cpu);

static PINNED_BAD: AtomicU32 = AtomicU32::new(0);
static PINNED_READY: Semaphore = Semaphore::new(0, 1000);
static PINNED_NEXT: AtomicUsize = AtomicUsize::new(0);

fn stay_pinned() {
    let me = PINNED_NEXT.fetch_add(1, SeqCst);
    for round in 0..400 {
        if current_cpu() != me {
            PINNED_BAD.fetch_add(1, SeqCst);
        }
        match round % 4 {
            0 => yield_now(),
            1 => sleep(1),
            2 => {
                let _ = PINNED_READY.take(Timeout::from_millis(1));
            }
            _ => PINNED_READY.give(),
        }
    }
}

fn get_in_the_way() {
    for round in 0..4000 {
        if round % 16 == 0 {
            sleep(1);
        } else {
            yield_now();
        }
    }
}

hermes::thread!(PINNED_0, stack = THREAD_STACK, priority = 6, stay_pinned);
hermes::thread!(PINNED_1, stack = THREAD_STACK, priority = 6, stay_pinned);
hermes::thread!(PINNED_2, stack = THREAD_STACK, priority = 6, stay_pinned);
hermes::thread!(PINNED_3, stack = THREAD_STACK, priority = 6, stay_pinned);
hermes::thread!(FREE_0, stack = THREAD_STACK, priority = 6, get_in_the_way);
hermes::thread!(FREE_1, stack = THREAD_STACK, priority = 6, get_in_the_way);

hermes::ktest! {
    fn a_thread_goes_where_its_told() {
        for _ in 0..200 {
            for cpu in 0..CPUS {
                set_current_cpu_mask(cpu_bit(cpu));
                assert_eq!(current_cpu(), cpu);
            }
        }
        back_to_any_cpu();
    }

    fn a_thread_that_loses_its_cpu_moves_to_a_free_one() {
        for _ in 0..50 {
            WANDERER_STOP.store(false, SeqCst);
            WANDERER_LAST.store(usize::MAX, SeqCst);
            WANDERER.start();
            spin_until(|| WANDERER_LAST.load(SeqCst) != usize::MAX);
            // Nothing here is pinned but the one doing the pushing, whose only choice is that CPU. It's
            // the other's CPU as of now: the other may move, but that's the point, and it'd end this.
            let there = WANDERER_LAST.load(SeqCst);
            PUSHED.store(false, SeqCst);
            PUSHER.set_cpu_mask(cpu_bit(there));
            PUSHER.start();
            // No kernel call, not even a sleep, whose wake would have CPUs looking for other reasons.
            spin_until(|| PUSHED.load(SeqCst));
            PUSHER.join();
            WANDERER_STOP.store(true, SeqCst);
            WANDERER.join();
        }
    }

    fn a_pinned_thread_stays_there() {
        PINNED_0.set_cpu_mask(cpu_bit(0));
        PINNED_1.set_cpu_mask(cpu_bit(1));
        PINNED_2.set_cpu_mask(cpu_bit(2));
        PINNED_3.set_cpu_mask(cpu_bit(3));
        // They number themselves in the order they first get to run, which has to be this one.
        PINNED_NEXT.store(0, SeqCst);
        for (cpu, thread) in [&PINNED_0, &PINNED_1, &PINNED_2, &PINNED_3].into_iter().enumerate() {
            thread.start();
            spin_until(|| PINNED_NEXT.load(SeqCst) > cpu);
        }
        FREE_0.start();
        FREE_1.start();
        wait_for_all(&[&PINNED_0, &PINNED_1, &PINNED_2, &PINNED_3, &FREE_0, &FREE_1]);
        assert_eq!(PINNED_BAD.load(SeqCst), 0);
    }
}

// Waking another CPU up. Only the boot CPU has a timer, so no other can wake for any other reason.

static WAKE: [Semaphore; CPUS] = [const { Semaphore::new(0, 1) }; CPUS];
static WOKEN: Semaphore = Semaphore::new(0, 1);
static WAKE_NEXT: AtomicUsize = AtomicUsize::new(0);
const WAKES: u32 = 2_000;

fn wait_to_be_woken() {
    let me = WAKE_NEXT.fetch_add(1, SeqCst);
    for _ in 0..WAKES {
        WAKE[me].take(Timeout::Forever).unwrap();
        assert_eq!(current_cpu(), me);
        WOKEN.give();
    }
}

hermes::thread!(WOKEN_0, stack = THREAD_STACK, priority = 4, wait_to_be_woken);
hermes::thread!(WOKEN_1, stack = THREAD_STACK, priority = 4, wait_to_be_woken);
hermes::thread!(WOKEN_2, stack = THREAD_STACK, priority = 4, wait_to_be_woken);
hermes::thread!(WOKEN_3, stack = THREAD_STACK, priority = 4, wait_to_be_woken);

static SPINNER_STOP: AtomicBool = AtomicBool::new(false);
static SPINNING: AtomicBool = AtomicBool::new(false);

fn just_spin() {
    SPINNING.store(true, SeqCst);
    spin_until(|| SPINNER_STOP.load(SeqCst));
}

static PREEMPT: Semaphore = Semaphore::new(0, 1);
static PREEMPT_RAN: AtomicU32 = AtomicU32::new(0);

fn preempt_the_spinner() {
    loop {
        PREEMPT.take(Timeout::Forever).unwrap();
        PREEMPT_RAN.fetch_add(1, SeqCst);
    }
}

hermes::thread!(SPINNER, stack = THREAD_STACK, priority = 20, just_spin);
hermes::thread!(PREEMPTER, stack = THREAD_STACK, priority = 3, preempt_the_spinner);

hermes::ktest! {
    fn a_cpu_asleep_is_woken_by_another() {
        for (cpu, thread) in [&WOKEN_0, &WOKEN_1, &WOKEN_2, &WOKEN_3].into_iter().enumerate() {
            thread.set_cpu_mask(cpu_bit(cpu));
            WAKE_NEXT.store(cpu, SeqCst);
            thread.start();
            spin_until(|| WAKE_NEXT.load(SeqCst) > cpu);
        }
        for round in 0..WAKES as usize * CPUS {
            WAKE[round % CPUS].give();
            WOKEN.take(Timeout::Forever).unwrap();
        }
        wait_for_all(&[&WOKEN_0, &WOKEN_1, &WOKEN_2, &WOKEN_3]);
    }

    fn a_better_thread_takes_a_busy_cpu_at_once() {
        // Each CPU in turn, and it's never going to give up by itself.
        for cpu in 0..CPUS {
            // Off whichever CPU this is, as the spinner stays on its one.
            set_current_cpu_mask(ALL_CPUS & !cpu_bit(cpu));
            SPINNING.store(false, SeqCst);
            SPINNER_STOP.store(false, SeqCst);
            SPINNER.set_cpu_mask(cpu_bit(cpu));
            SPINNER.start();
            spin_until(|| SPINNING.load(SeqCst));
            PREEMPTER.set_cpu_mask(cpu_bit(cpu));
            if PREEMPTER.is_finished() {
                PREEMPTER.start();
            }
            for round in 1..=500 {
                let before = PREEMPT_RAN.load(SeqCst);
                PREEMPT.give();
                spin_until(|| PREEMPT_RAN.load(SeqCst) > before);
                let _ = round;
            }
            SPINNER_STOP.store(true, SeqCst);
            SPINNER.join();
            // A thread blocked on its semaphore won't get in the way of the next CPU's, and moves there
            // when it's next woken.
        }
        back_to_any_cpu();
    }
}

// Time slices, on CPUs that have no timer.

static SLICE_A: AtomicU64 = AtomicU64::new(0);
static SLICE_B: AtomicU64 = AtomicU64::new(0);
static SLICE_STOP: AtomicBool = AtomicBool::new(false);

fn count_a() {
    while !SLICE_STOP.load(SeqCst) {
        SLICE_A.fetch_add(1, SeqCst);
    }
}

fn count_b() {
    while !SLICE_STOP.load(SeqCst) {
        SLICE_B.fetch_add(1, SeqCst);
    }
}

hermes::thread!(SLICE_THREAD_A, stack = THREAD_STACK, priority = 7, count_a);
hermes::thread!(SLICE_THREAD_B, stack = THREAD_STACK, priority = 7, count_b);

hermes::ktest! {
    fn equals_on_one_cpu_take_turns() {
        for cpu in 1..CPUS {
            SLICE_STOP.store(false, SeqCst);
            SLICE_A.store(0, SeqCst);
            SLICE_B.store(0, SeqCst);
            SLICE_THREAD_A.set_cpu_mask(cpu_bit(cpu));
            SLICE_THREAD_B.set_cpu_mask(cpu_bit(cpu));
            SLICE_THREAD_A.start();
            SLICE_THREAD_B.start();
            // Over several turns each, or it could be just the once.
            for _ in 0..4 {
                let a = SLICE_A.load(SeqCst);
                spin_until(|| SLICE_A.load(SeqCst) > a + 1);
                let b = SLICE_B.load(SeqCst);
                spin_until(|| SLICE_B.load(SeqCst) > b + 1);
            }
            SLICE_STOP.store(true, SeqCst);
            wait_for_all(&[&SLICE_THREAD_A, &SLICE_THREAD_B]);
        }
    }
}

// Ending threads that are running on another CPU.

static ABORT_COUNT: AtomicU64 = AtomicU64::new(0);
static ABORT_ON: AtomicUsize = AtomicUsize::new(usize::MAX);

fn run_until_stopped() {
    ABORT_ON.store(current_cpu(), SeqCst);
    loop {
        ABORT_COUNT.fetch_add(1, SeqCst);
    }
}

hermes::thread!(VICTIM, stack = THREAD_STACK, priority = 6, run_until_stopped);

static STUBBORN_MASKED: AtomicBool = AtomicBool::new(false);
static STUBBORN_MAY_UNMASK: AtomicBool = AtomicBool::new(false);

fn run_with_interrupts_masked() {
    let key = Cpu::irq_lock();
    STUBBORN_MASKED.store(true, SeqCst);
    spin_until(|| STUBBORN_MAY_UNMASK.load(SeqCst));
    Cpu::irq_unlock(key);
    loop {
        core::hint::spin_loop();
    }
}

hermes::thread!(STUBBORN, stack = THREAD_STACK, priority = 6, run_with_interrupts_masked);

fn abort_the_stubborn() {
    STUBBORN.abort();
}

hermes::thread!(ABORTER, stack = THREAD_STACK, priority = 6, abort_the_stubborn);

fn exited_threads() -> usize {
    let threads = (0..hermes_config::MAX_THREADS as usize).filter_map(hermes::thread::info);
    threads.filter(|t| t.status == ThreadStatus::Exited).count()
}

static NEVER: Semaphore = Semaphore::new(0, 1);
static NEVER_GOT: AtomicBool = AtomicBool::new(false);

fn wait_for_nothing() {
    NEVER.take(Timeout::Forever).unwrap();
    NEVER_GOT.store(true, SeqCst);
}

hermes::thread!(BLOCKED_VICTIM, stack = THREAD_STACK, priority = 6, wait_for_nothing);

static HELD_MUTEX: Mutex = Mutex::new();
static HOLDING: AtomicBool = AtomicBool::new(false);

fn hold_and_spin() {
    HELD_MUTEX.lock(Timeout::Forever).unwrap();
    HOLDING.store(true, SeqCst);
    loop {
        core::hint::spin_loop();
    }
}

hermes::thread!(HOLDER_VICTIM, stack = THREAD_STACK, priority = 6, hold_and_spin);

hermes::ktest! {
    fn a_thread_running_on_another_cpu_can_be_aborted() {
        for round in 0..300 {
            let cpu = round % CPUS;
            set_current_cpu_mask(ALL_CPUS & !cpu_bit(cpu));
            VICTIM.set_cpu_mask(cpu_bit(cpu));
            ABORT_ON.store(usize::MAX, SeqCst);
            VICTIM.start();
            spin_until(|| ABORT_ON.load(SeqCst) == cpu);
            let before = ABORT_COUNT.load(SeqCst);
            spin_until(|| ABORT_COUNT.load(SeqCst) > before);
            VICTIM.abort();
            // Not just on its way: it's gone, and nothing it does can be seen after this.
            assert!(VICTIM.is_finished());
            assert_eq!(VICTIM.end(), Some(ThreadEnd::Killed));
            let after = ABORT_COUNT.load(SeqCst);
            for _ in 0..1000 {
                core::hint::spin_loop();
            }
            assert_eq!(ABORT_COUNT.load(SeqCst), after);
        }
        back_to_any_cpu();
    }

    // verifies: HRM-THREAD-003
    fn a_thread_isnt_finished_until_its_off_its_cpu() {
        STUBBORN.start();
        spin_until(|| STUBBORN_MASKED.load(SeqCst));
        let before = exited_threads();
        ABORTER.start();
        // The kernel has it down as ended. Its CPU can't have heard, with interrupts masked.
        spin_until(|| exited_threads() > before);
        assert!(!STUBBORN.is_finished(), "finished, and it's still running");
        assert_eq!(STUBBORN.end(), None);
        STUBBORN_MAY_UNMASK.store(true, SeqCst);
        ABORTER.join();
        assert!(STUBBORN.is_finished());
        assert_eq!(STUBBORN.end(), Some(ThreadEnd::Killed));
    }

    fn a_blocked_thread_can_be_aborted() {
        BLOCKED_AT_REST.store(blocked_threads(), SeqCst);
        BLOCKED_VICTIM.start();
        yield_until_blocked();
        BLOCKED_VICTIM.abort();
        assert_eq!(BLOCKED_VICTIM.end(), Some(ThreadEnd::Killed));
        // What it was waiting for doesn't go to it, as it's not on the list any more.
        NEVER.give();
        assert_eq!(NEVER.count(), 1);
        assert!(!NEVER_GOT.load(SeqCst));
    }

    fn an_aborted_threads_mutex_is_let_go() {
        HOLDING.store(false, SeqCst);
        HOLDER_VICTIM.start();
        spin_until(|| HOLDING.load(SeqCst));
        HOLDER_VICTIM.abort();
        HELD_MUTEX.lock(Timeout::NoWait).unwrap();
        HELD_MUTEX.unlock().unwrap();
    }
}

// A thread that's finished can be started again at once, on the same stack, from anywhere, which
// is only safe if finishing means it's really off that stack.

static RESTARTS: AtomicU64 = AtomicU64::new(0);

fn just_finish() {
    RESTARTS.fetch_add(1, SeqCst);
}

hermes::thread!(SHORT_LIVED_0, stack = THREAD_STACK, priority = 6, just_finish);
hermes::thread!(SHORT_LIVED_1, stack = THREAD_STACK, priority = 6, just_finish);

fn restart_constantly() {
    for _ in 0..3000 {
        SHORT_LIVED_1.start();
        spin_until(|| SHORT_LIVED_1.is_finished());
    }
}

hermes::thread!(RESTARTER, stack = THREAD_STACK, priority = 6, restart_constantly);

hermes::ktest! {
    fn a_thread_can_be_restarted_as_soon_as_its_finished() {
        RESTARTS.store(0, SeqCst);
        RESTARTER.start();
        for _ in 0..3000 {
            SHORT_LIVED_0.start();
            spin_until(|| SHORT_LIVED_0.is_finished());
        }
        RESTARTER.join();
        assert_eq!(RESTARTS.load(SeqCst), 6000);
    }
}

// How deep in the kernel lock a thread is goes with it. Kernel code holds it more than once at a switch.

static DEEP_READY: AtomicBool = AtomicBool::new(false);
static DEEP_GO: AtomicBool = AtomicBool::new(false);
static SHALLOW_RUNNING: AtomicBool = AtomicBool::new(false);
static SHALLOW_MAY_END: AtomicBool = AtomicBool::new(false);

fn switch_while_deep() {
    DEEP_READY.store(true, SeqCst);
    spin_until(|| DEEP_GO.load(SeqCst));
    let _outer = hermes::lock::KernelGuard::lock();
    let _inner = hermes::lock::KernelGuard::lock();
    yield_now();
}

fn shallow_on_the_same_cpu() {
    // It has no lock now, so nothing it's doing should stop another CPU having it.
    SHALLOW_RUNNING.store(true, SeqCst);
    spin_until(|| SHALLOW_MAY_END.load(SeqCst));
}

hermes::thread!(DEEP, stack = THREAD_STACK, priority = 6, switch_while_deep);
hermes::thread!(SHALLOW, stack = THREAD_STACK, priority = 6, shallow_on_the_same_cpu);

hermes::ktest! {
    fn a_switch_takes_how_deep_the_lock_is_with_it() {
        set_current_cpu_mask(cpu_bit(0));
        for _ in 0..100 {
            for flag in [&DEEP_READY, &DEEP_GO, &SHALLOW_RUNNING, &SHALLOW_MAY_END] {
                flag.store(false, SeqCst);
            }
            DEEP.set_cpu_mask(cpu_bit(1));
            SHALLOW.set_cpu_mask(cpu_bit(1));
            DEEP.start();
            spin_until(|| DEEP_READY.load(SeqCst));
            SHALLOW.start();
            DEEP_GO.store(true, SeqCst);
            spin_until(|| SHALLOW_RUNNING.load(SeqCst));
            // Any kernel call. It's stuck here if the other CPU has the lock for good.
            let _ = now();
            SHALLOW_MAY_END.store(true, SeqCst);
            wait_for_all(&[&DEEP, &SHALLOW]);
        }
        back_to_any_cpu();
    }
}

// Time: there's one timer, and every CPU has things waiting on it.

static TIMED_OUT: AtomicU32 = AtomicU32::new(0);
static NOBODY_GIVES: [Semaphore; CPUS] = [const { Semaphore::new(0, 1) }; CPUS];
static TIMEOUT_NEXT: AtomicUsize = AtomicUsize::new(0);

fn time_out_repeatedly() {
    let me = TIMEOUT_NEXT.fetch_add(1, SeqCst);
    for wait in 0..30 {
        let ticks = 1 + wait % 7;
        let start = now();
        let result = NOBODY_GIVES[me].take(Timeout::Ticks(ticks));
        assert_eq!(result, Err(hermes::thread::WaitError::TimedOut));
        assert!(now() - start >= ticks, "woken early");
        assert_eq!(current_cpu(), me);
        TIMED_OUT.fetch_add(1, SeqCst);
        let start = now();
        sleep(1 + wait % 3);
        assert!(
            now() - start >= hermes::time::millis_to_ticks(1 + wait % 3),
            "slept short"
        );
    }
}

hermes::thread!(TIMED_0, stack = THREAD_STACK, priority = 6, time_out_repeatedly);
hermes::thread!(TIMED_1, stack = THREAD_STACK, priority = 6, time_out_repeatedly);
hermes::thread!(TIMED_2, stack = THREAD_STACK, priority = 6, time_out_repeatedly);
hermes::thread!(TIMED_3, stack = THREAD_STACK, priority = 6, time_out_repeatedly);

hermes::ktest! {
    fn timeouts_end_on_every_cpu() {
        for (cpu, thread) in [&TIMED_0, &TIMED_1, &TIMED_2, &TIMED_3].into_iter().enumerate() {
            thread.set_cpu_mask(cpu_bit(cpu));
            TIMEOUT_NEXT.store(cpu, SeqCst);
            thread.start();
            spin_until(|| TIMEOUT_NEXT.load(SeqCst) > cpu);
        }
        wait_for_all(&[&TIMED_0, &TIMED_1, &TIMED_2, &TIMED_3]);
        assert_eq!(TIMED_OUT.load(SeqCst) as usize, 30 * CPUS);
    }
}

// Work, whose handler is running on another CPU when it's cancelled.

static WORK_RUNNING: AtomicBool = AtomicBool::new(false);
static WORK_RELEASE: AtomicBool = AtomicBool::new(false);
static WORK_RAN: AtomicU32 = AtomicU32::new(0);

fn long_handler() {
    WORK_RUNNING.store(true, SeqCst);
    spin_until(|| WORK_RELEASE.load(SeqCst));
    WORK_RUNNING.store(false, SeqCst);
    WORK_RAN.fetch_add(1, SeqCst);
}

static LONG_WORK: Work = Work::new(long_handler);
static CANCELLING: AtomicBool = AtomicBool::new(false);

fn release_the_handler() {
    spin_until(|| CANCELLING.load(SeqCst));
    // Whoever's cancelling has had its chance to come straight back, if it was going to.
    for _ in 0..20_000 {
        core::hint::spin_loop();
    }
    WORK_RELEASE.store(true, SeqCst);
}

hermes::thread!(RELEASER, stack = THREAD_STACK, priority = 9, release_the_handler);

hermes::ktest! {
    fn cancelling_work_waits_for_a_handler_on_another_cpu() {
        for round in 0..100u32 {
            WORK_RUNNING.store(false, SeqCst);
            WORK_RELEASE.store(false, SeqCst);
            CANCELLING.store(false, SeqCst);
            let _ = LONG_WORK.submit();
            spin_until(|| WORK_RUNNING.load(SeqCst));
            RELEASER.start();
            CANCELLING.store(true, SeqCst);
            LONG_WORK.cancel_sync().unwrap();
            assert!(!WORK_RUNNING.load(SeqCst), "returned with the handler still running");
            assert!(WORK_RELEASE.load(SeqCst));
            assert_eq!(WORK_RAN.load(SeqCst), round + 1);
            RELEASER.join();
        }
    }
}

// Each CPU has its own interrupt state. A handler on one says nothing of a thread on another.

static IN_HANDLER: AtomicBool = AtomicBool::new(false);
static HANDLER_CPU: AtomicUsize = AtomicUsize::new(usize::MAX);
static SEEN_FROM_THREAD: AtomicBool = AtomicBool::new(false);
static HANDLER_MAY_END: AtomicBool = AtomicBool::new(false);

fn on_soft_line() {
    HANDLER_CPU.store(current_cpu(), SeqCst);
    assert!(hermes::irq::in_isr());
    IN_HANDLER.store(true, SeqCst);
    spin_until(|| HANDLER_MAY_END.load(SeqCst));
    IN_HANDLER.store(false, SeqCst);
}

static RAISE_ON: AtomicUsize = AtomicUsize::new(0);

fn raise_from_here() {
    hermes::irq::raise_soft();
    // It's masked in the handler's frame by then, so this can't be reached till it's over.
    assert!(!hermes::irq::in_isr());
    let _ = RAISE_ON.load(SeqCst);
}

hermes::thread!(RAISER, stack = THREAD_STACK, priority = 4, raise_from_here);

hermes::ktest! {
    fn each_cpu_has_its_own_interrupt_nesting() {
        hermes::irq::connect(hermes::irq::SOFT_LINE, 0, on_soft_line).unwrap();
        for cpu in 0..CPUS {
            set_current_cpu_mask(ALL_CPUS & !cpu_bit(cpu));
            HANDLER_MAY_END.store(false, SeqCst);
            HANDLER_CPU.store(usize::MAX, SeqCst);
            RAISER.set_cpu_mask(cpu_bit(cpu));
            RAISER.start();
            spin_until(|| IN_HANDLER.load(SeqCst));
            // That CPU is in a handler, and this one's not.
            assert_eq!(HANDLER_CPU.load(SeqCst), cpu);
            assert!(!hermes::irq::in_isr());
            SEEN_FROM_THREAD.store(true, SeqCst);
            HANDLER_MAY_END.store(true, SeqCst);
            RAISER.join();
        }
        hermes::irq::disconnect(hermes::irq::SOFT_LINE);
        back_to_any_cpu();
    }
}

// Handlers on all of them at the same moment, each with what's on its own stack left alone.

static IN_ALL_HANDLERS: AtomicUsize = AtomicUsize::new(0);
static STACKS_BAD: AtomicU32 = AtomicU32::new(0);
static STACK_DONE: AtomicUsize = AtomicUsize::new(0);

fn on_soft_line_everywhere() {
    let cpu = current_cpu() as u64;
    let mut pattern: [u64; 128] = core::array::from_fn(|i| cpu << 32 | i as u64);
    core::hint::black_box(&mut pattern);
    IN_ALL_HANDLERS.fetch_add(1, SeqCst);
    spin_until(|| IN_ALL_HANDLERS.load(SeqCst) >= CPUS);
    core::hint::black_box(&mut pattern);
    for (i, word) in pattern.iter().enumerate() {
        if *word != cpu << 32 | i as u64 {
            STACKS_BAD.fetch_add(1, SeqCst);
        }
    }
    STACK_DONE.fetch_add(1, SeqCst);
}

fn raise_once() {
    hermes::irq::raise_soft();
}

hermes::thread!(ALL_RAISER_0, stack = THREAD_STACK, priority = 4, raise_once);
hermes::thread!(ALL_RAISER_1, stack = THREAD_STACK, priority = 4, raise_once);
hermes::thread!(ALL_RAISER_2, stack = THREAD_STACK, priority = 4, raise_once);
hermes::thread!(ALL_RAISER_3, stack = THREAD_STACK, priority = 4, raise_once);

// A CPU's interrupts from software and from other CPUs can arrive at once, and are two different things.

static SOFT_HANDLED: AtomicBool = AtomicBool::new(false);
static MASKED: AtomicBool = AtomicBool::new(false);
static GAVE: AtomicBool = AtomicBool::new(false);
static BOTH_WAKE: Semaphore = Semaphore::new(0, 1);
static BOTH_WOKEN: AtomicBool = AtomicBool::new(false);

fn on_soft_line_note() {
    SOFT_HANDLED.store(true, SeqCst);
}

fn woken_with_soft_pending() {
    BOTH_WAKE.take(Timeout::Forever).unwrap();
    BOTH_WOKEN.store(true, SeqCst);
}

fn raise_masked() {
    let key = Cpu::irq_lock();
    hermes::irq::raise_soft();
    MASKED.store(true, SeqCst);
    spin_until(|| GAVE.load(SeqCst));
    Cpu::irq_unlock(key);
}

hermes::thread!(
    BOTH_WOKEN_THREAD,
    stack = THREAD_STACK,
    priority = 3,
    woken_with_soft_pending
);
hermes::thread!(BOTH_RAISER, stack = THREAD_STACK, priority = 5, raise_masked);

hermes::ktest! {
    fn handlers_at_once_keep_to_their_own_stacks() {
        hermes::irq::connect(hermes::irq::SOFT_LINE, 0, on_soft_line_everywhere).unwrap();
        for _ in 0..50 {
            IN_ALL_HANDLERS.store(0, SeqCst);
            STACK_DONE.store(0, SeqCst);
            let raisers = [&ALL_RAISER_0, &ALL_RAISER_1, &ALL_RAISER_2, &ALL_RAISER_3];
            for (cpu, thread) in raisers.into_iter().enumerate() {
                thread.set_cpu_mask(cpu_bit(cpu));
                thread.start();
            }
            wait_for_all(&raisers);
            assert_eq!(STACK_DONE.load(SeqCst), CPUS);
        }
        hermes::irq::disconnect(hermes::irq::SOFT_LINE);
        assert_eq!(STACKS_BAD.load(SeqCst), 0);
    }

    fn a_soft_interrupt_and_one_from_another_cpu_both_arrive() {
        hermes::irq::connect(hermes::irq::SOFT_LINE, 0, on_soft_line_note).unwrap();
        set_current_cpu_mask(cpu_bit(0));
        for _ in 0..200 {
            SOFT_HANDLED.store(false, SeqCst);
            MASKED.store(false, SeqCst);
            GAVE.store(false, SeqCst);
            BOTH_WOKEN.store(false, SeqCst);
            BOTH_WOKEN_THREAD.set_cpu_mask(cpu_bit(2));
            BOTH_RAISER.set_cpu_mask(cpu_bit(2));
            BLOCKED_AT_REST.store(blocked_threads(), SeqCst);
            BOTH_WOKEN_THREAD.start();
            // It's blocked before the other's started, as nothing else is keeping it off that CPU.
            yield_until_blocked();
            BOTH_RAISER.start();
            spin_until(|| MASKED.load(SeqCst));
            BOTH_WAKE.give();
            GAVE.store(true, SeqCst);
            spin_until(|| SOFT_HANDLED.load(SeqCst) && BOTH_WOKEN.load(SeqCst));
            wait_for_all(&[&BOTH_WOKEN_THREAD, &BOTH_RAISER]);
        }
        hermes::irq::disconnect(hermes::irq::SOFT_LINE);
        back_to_any_cpu();
    }
}

fn blocked_threads() -> usize {
    let threads = (0..hermes_config::MAX_THREADS as usize).filter_map(hermes::thread::info);
    threads.filter(|t| t.status == ThreadStatus::Blocked).count()
}

/// Waits for what's just been started to get to the semaphore that nobody's given yet.
fn yield_until_blocked() {
    spin_until(|| blocked_threads() > BLOCKED_AT_REST.load(SeqCst));
}

static BLOCKED_AT_REST: AtomicUsize = AtomicUsize::new(0);

// The scheduler lock is for the CPU it's taken on. Others carry on.

static LOCK_TAKEN: AtomicBool = AtomicBool::new(false);
static MAY_UNLOCK: AtomicBool = AtomicBool::new(false);
static URGENT_RAN: AtomicBool = AtomicBool::new(false);
static OTHER_CPU_RAN: AtomicBool = AtomicBool::new(false);

fn hold_scheduler_lock() {
    hermes::thread::sched_lock();
    LOCK_TAKEN.store(true, SeqCst);
    spin_until(|| MAY_UNLOCK.load(SeqCst));
    assert!(!URGENT_RAN.load(SeqCst), "preempted under the scheduler lock");
    hermes::thread::sched_unlock();
    // It gets the CPU as the lock goes.
    assert!(URGENT_RAN.load(SeqCst), "not preempted when the lock went");
}

fn urgent() {
    URGENT_RAN.store(true, SeqCst);
}

fn elsewhere() {
    OTHER_CPU_RAN.store(true, SeqCst);
}

hermes::thread!(LOCK_HOLDER, stack = THREAD_STACK, priority = 7, hold_scheduler_lock);
hermes::thread!(URGENT, stack = THREAD_STACK, priority = 2, urgent);
hermes::thread!(ELSEWHERE, stack = THREAD_STACK, priority = 2, elsewhere);

hermes::ktest! {
    fn the_scheduler_lock_keeps_one_cpu_and_no_other() {
        set_current_cpu_mask(cpu_bit(0));
        LOCK_HOLDER.set_cpu_mask(cpu_bit(1));
        URGENT.set_cpu_mask(cpu_bit(1));
        ELSEWHERE.set_cpu_mask(cpu_bit(2));
        LOCK_HOLDER.start();
        spin_until(|| LOCK_TAKEN.load(SeqCst));
        URGENT.start();
        ELSEWHERE.start();
        spin_until(|| OTHER_CPU_RAN.load(SeqCst));
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }
        MAY_UNLOCK.store(true, SeqCst);
        wait_for_all(&[&LOCK_HOLDER, &URGENT, &ELSEWHERE]);
        back_to_any_cpu();
    }
}

hermes::ktest_main!("smp");
