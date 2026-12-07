//! `WORKQUEUE_WORK_TIMEOUT` with several CPUs: an item that runs too long while making kernel calls, on a
//! CPU other than the boot CPU, whose timer interrupt ends its queue's thread. That thread can be spinning
//! for the kernel lock at the time, and must stop there. Many times over, each a queue of its own.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::smp::{cpu_bit, current_cpu};
use hermes::sync::Semaphore;
use hermes::thread::{set_current_cpu_mask, sleep, yield_now};
use hermes::time::Timeout;
use hermes::workq::{Work, WorkQueueConfig};

const CONFIG: WorkQueueConfig = WorkQueueConfig {
    work_timeout_ms: 20,
    ..WorkQueueConfig::DEFAULT
};

static UNITS: Semaphore = Semaphore::new(0, 1);
static RAN_ON: AtomicU32 = AtomicU32::new(u32::MAX);
static FINISHED: AtomicBool = AtomicBool::new(false);

/// Never finishes: kernel calls, one after another, each acting on the thread making it.
fn busy() {
    RAN_ON.store(current_cpu() as u32, SeqCst);
    let mut n: u32 = 0;
    loop {
        n = n.wrapping_add(1);
        match n % 3 {
            0 => yield_now(),
            1 => {
                UNITS.give();
                let _ = UNITS.take(Timeout::NoWait);
            }
            _ => {
                let _ = UNITS.take(Timeout::Ticks(1));
            }
        }
        if n == u32::MAX {
            FINISHED.store(true, SeqCst);
        }
    }
}

static ITEMS: [Work; 8] = [const { Work::new(busy) }; 8];

macro_rules! queues {
    ($($name:ident),+) => {
        $( hermes::workqueue!($name, stack = 8192, priority = 5, config = CONFIG); )+
        static QUEUES: &[&hermes::workq::WorkQueue] = &[$(&$name),+];
    };
}

queues!(Q0, Q1, Q2, Q3, Q4, Q5, Q6, Q7);

hermes::ktest! {
    // verifies: HRM-THREAD-005
    fn an_item_too_long_on_another_cpu_ends_its_queue_there() {
        set_current_cpu_mask(cpu_bit(0));
        for (round, queue) in QUEUES.iter().enumerate() {
            queue.start();
            RAN_ON.store(u32::MAX, SeqCst);
            ITEMS[round].submit_to(queue);
            let mut waited = 0;
            while queue.overran().is_none() {
                sleep(1);
                waited += 1;
                assert!(waited < 5_000, "round {round}: the item was never stopped");
            }
            assert!(!FINISHED.load(SeqCst));
        }
    }
}

hermes::ktest_main!("smp_work_timeout");
