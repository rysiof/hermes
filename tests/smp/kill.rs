//! Ending a thread that's in the middle of kernel calls on another CPU, again and again. The thread may be
//! spinning for the kernel lock, with interrupts masked, when it's ended, and then gets the lock before the
//! interrupt that says so: it mustn't go on to yield, wait or block as if it were still on the run queue.
//! See §7.70. With more than one CPU only.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::smp::{cpu_bit, current_cpu};
use hermes::sync::{Mutex, Semaphore, SpinLock};
use hermes::thread::{current_priority, set_current_cpu_mask, set_current_priority, sleep_ticks, yield_now};
use hermes::time::Timeout;

const ROUNDS: u32 = 400;

static ROUND: AtomicU32 = AtomicU32::new(0);
static STARTED: AtomicU32 = AtomicU32::new(0);
static UNITS: Semaphore = Semaphore::new(0, 1);
static LOCK: Mutex = Mutex::new();

/// Kernel calls, as fast as it can, each of which acts on the thread making it.
fn busy() {
    STARTED.store(ROUND.load(SeqCst), SeqCst);
    let mut n: u32 = 0;
    loop {
        n = n.wrapping_add(1);
        match n % 5 {
            0 => yield_now(),
            1 => {
                UNITS.give();
                let _ = UNITS.take(Timeout::NoWait);
            }
            2 => {
                let _ = UNITS.take(Timeout::Ticks(1));
            }
            // Held across a wait: an ended thread that went on to take it would keep it for good.
            3 => {
                if LOCK.lock(Timeout::Forever).is_ok() {
                    sleep_ticks(1);
                    let _ = LOCK.unlock();
                }
            }
            _ => sleep_ticks(1),
        }
    }
}

hermes::thread!(BUSY, stack = 8192, priority = 5, busy);

static SPIN: SpinLock<u32> = SpinLock::new(0);

/// Kernel calls under a spinlock, none of which wait, but which wake others and set its own priority.
fn spinning() {
    STARTED.store(ROUND.load(SeqCst), SeqCst);
    loop {
        let mut held = SPIN.lock();
        *held += 1;
        UNITS.give();
        let _ = UNITS.take(Timeout::NoWait);
        set_current_priority(current_priority());
        UNITS.give();
        let _ = UNITS.take(Timeout::NoWait);
        *held += 1;
        drop(held);
    }
}

hermes::thread!(SPINNING, stack = 8192, priority = 5, spinning);

static SAW_ITSELF_ENDED: AtomicU32 = AtomicU32::new(0);

/// With interrupts masked, so nothing but the kernel lock can stop it, it asks after itself until it's ended.
fn masked() {
    use hermes::{Arch, Cpu};
    STARTED.store(ROUND.load(SeqCst), SeqCst);
    let me = usize::from(hermes::thread::current().0);
    let _key = Cpu::irq_lock();
    loop {
        if hermes::thread::info(me).is_some_and(|info| info.status == hermes::thread::ThreadStatus::Exited) {
            SAW_ITSELF_ENDED.fetch_add(1, SeqCst);
        }
    }
}

hermes::thread!(MASKED, stack = 8192, priority = 5, masked);

hermes::ktest! {
    // verifies: HRM-THREAD-005
    fn a_thread_ended_in_the_middle_of_kernel_calls_stays_ended() {
        set_current_cpu_mask(cpu_bit(0));
        BUSY.set_cpu_mask(cpu_bit(1));
        for round in 1..=ROUNDS {
            ROUND.store(round, SeqCst);
            BUSY.start();
            while STARTED.load(SeqCst) != round {
                core::hint::spin_loop();
            }
            // A different moment in its loop each time.
            for _ in 0..(round % 97) * 13 {
                core::hint::spin_loop();
            }
            BUSY.abort();
            assert!(BUSY.is_finished());
        }
        // Nothing it held is left held.
        LOCK.lock(Timeout::NoWait).expect("the mutex was left held");
        LOCK.unlock().unwrap();
        assert_eq!(current_cpu(), 0);
    }

    // verifies: HRM-THREAD-005
    fn a_thread_ended_makes_no_kernel_call_after() {
        set_current_cpu_mask(cpu_bit(0));
        MASKED.set_cpu_mask(cpu_bit(1));
        for round in 2 * ROUNDS + 1..=2 * ROUNDS + 20 {
            ROUND.store(round, SeqCst);
            MASKED.start();
            while STARTED.load(SeqCst) != round {
                core::hint::spin_loop();
            }
            MASKED.abort();
            assert!(MASKED.is_finished());
        }
        assert_eq!(SAW_ITSELF_ENDED.load(SeqCst), 0, "an ended thread's kernel call went ahead");
    }

    // verifies: HRM-THREAD-005
    fn a_thread_ended_holding_a_spinlock_lets_go_of_it_first() {
        set_current_cpu_mask(cpu_bit(0));
        SPINNING.set_cpu_mask(cpu_bit(1));
        for round in ROUNDS + 1..=2 * ROUNDS {
            ROUND.store(round, SeqCst);
            SPINNING.start();
            while STARTED.load(SeqCst) != round {
                core::hint::spin_loop();
            }
            for _ in 0..(round % 89) * 11 {
                core::hint::spin_loop();
            }
            SPINNING.abort();
            assert!(SPINNING.is_finished());
            // Had it been switched away holding it, this would wait for good.
            let held = SPIN.lock();
            assert!(*held % 2 == 0, "ended between its two steps");
            drop(held);
        }
        assert_eq!(current_cpu(), 0);
    }
}

hermes::ktest_main!("smp_kill");
