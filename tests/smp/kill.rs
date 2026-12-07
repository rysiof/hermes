//! Ending a thread that's in the middle of kernel calls on another CPU, again and again. The thread may be
//! spinning for the kernel lock, with interrupts masked, when it's ended, and then gets the lock before the
//! interrupt that says so: it mustn't go on to yield, wait or block as if it were still on the run queue.
//! See §7.70. With more than one CPU only.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::smp::{cpu_bit, current_cpu};
use hermes::sync::{Mutex, Semaphore};
use hermes::thread::{set_current_cpu_mask, sleep_ticks, yield_now};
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
            3 => {
                if LOCK.lock(Timeout::Forever).is_ok() {
                    let _ = LOCK.unlock();
                }
            }
            _ => sleep_ticks(1),
        }
    }
}

hermes::thread!(BUSY, stack = 8192, priority = 5, busy);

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
}

hermes::ktest_main!("smp_kill");
