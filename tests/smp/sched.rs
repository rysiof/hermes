//! What the other two schedulers mean with several CPUs.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::smp::{ALL_CPUS, cpu_bit, current_cpu};
use hermes::sync::Semaphore;
use hermes::thread::set_current_cpu_mask;
#[cfg(CONFIG_SCHED_FIFO)]
use hermes::thread::yield_now;
use hermes::time::Timeout;

const THREAD_STACK: usize = 8192;
const BUSY_CPU: usize = 1;

static STOP: AtomicBool = AtomicBool::new(false);
static SPINNING: AtomicBool = AtomicBool::new(false);
static OTHER_RAN: AtomicBool = AtomicBool::new(false);
static OTHER_RUNNING_ON: Semaphore = Semaphore::new(0, 1);

fn spin_until(mut condition: impl FnMut() -> bool) {
    while !condition() {
        core::hint::spin_loop();
    }
}

fn busy() {
    SPINNING.store(true, SeqCst);
    while !STOP.load(SeqCst) {
        #[cfg(CONFIG_SCHED_FIFO)]
        if YIELD_NOW.load(SeqCst) {
            YIELD_NOW.store(false, SeqCst);
            yield_now();
        }
        core::hint::spin_loop();
    }
}

fn other() {
    assert_eq!(current_cpu(), BUSY_CPU);
    OTHER_RAN.store(true, SeqCst);
    OTHER_RUNNING_ON.give();
}

hermes::thread!(BUSY, stack = THREAD_STACK, priority = 6, busy);
hermes::thread!(OTHER, stack = THREAD_STACK, priority = 6, other);

fn occupy_busy_cpu() {
    set_current_cpu_mask(ALL_CPUS & !cpu_bit(BUSY_CPU));
    BUSY.set_cpu_mask(cpu_bit(BUSY_CPU));
    OTHER.set_cpu_mask(cpu_bit(BUSY_CPU));
}

#[cfg(CONFIG_SCHED_FIFO)]
static YIELD_NOW: AtomicBool = AtomicBool::new(false);

#[cfg(CONFIG_SCHED_FIFO)]
static WOKEN: Semaphore = Semaphore::new(0, 1);
#[cfg(CONFIG_SCHED_FIFO)]
static WOKE: Semaphore = Semaphore::new(0, 1);

#[cfg(CONFIG_SCHED_FIFO)]
fn sleeper() {
    for _ in 0..500 {
        WOKEN.take(Timeout::Forever).unwrap();
        WOKE.give();
    }
}

#[cfg(CONFIG_SCHED_FIFO)]
hermes::thread!(SLEEPER, stack = THREAD_STACK, priority = 6, sleeper);

#[cfg(CONFIG_SCHED_FIFO)]
hermes::ktest! {
    // There's nothing better about any thread here, but an idle CPU is one that's doing nothing.
    fn an_idle_cpu_takes_what_comes() {
        SLEEPER.set_cpu_mask(cpu_bit(2));
        SLEEPER.start();
        for _ in 0..500 {
            WOKEN.give();
            WOKE.take(Timeout::Forever).unwrap();
        }
        SLEEPER.join();
    }

    fn a_running_thread_keeps_its_cpu_until_it_gives_it_up() {
        occupy_busy_cpu();
        BUSY.start();
        spin_until(|| SPINNING.load(SeqCst));
        OTHER.start();
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }
        assert!(!OTHER_RAN.load(SeqCst), "it was preempted");
        YIELD_NOW.store(true, SeqCst);
        OTHER_RUNNING_ON.take(Timeout::Forever).unwrap();
        STOP.store(true, SeqCst);
        BUSY.join();
        OTHER.join();
        set_current_cpu_mask(ALL_CPUS);
    }
}

#[cfg(CONFIG_SCHED_EDF)]
hermes::ktest! {
    fn an_earlier_deadline_takes_a_busy_cpu_and_a_later_one_doesnt() {
        occupy_busy_cpu();
        let far = hermes::time::now() + 100_000_000;
        BUSY.start_with_deadline(Some(far));
        spin_until(|| SPINNING.load(SeqCst));

        OTHER.start_with_deadline(Some(far + 1));
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }
        assert!(!OTHER_RAN.load(SeqCst), "a later deadline took the CPU");
        // It's ready, and has lost its turn, so it's a new start with the sooner one that shows it.
        STOP.store(true, SeqCst);
        OTHER_RUNNING_ON.take(Timeout::Forever).unwrap();
        OTHER.join();
        BUSY.join();

        STOP.store(false, SeqCst);
        SPINNING.store(false, SeqCst);
        OTHER_RAN.store(false, SeqCst);
        BUSY.start_with_deadline(Some(far));
        spin_until(|| SPINNING.load(SeqCst));
        OTHER.start_with_deadline(Some(far - 1));
        OTHER_RUNNING_ON.take(Timeout::Forever).unwrap();
        assert!(!STOP.load(SeqCst));
        STOP.store(true, SeqCst);
        OTHER.join();
        BUSY.join();
        set_current_cpu_mask(ALL_CPUS);
    }
}

hermes::ktest_main!("smp_sched");
