//! A thread ended from another CPU while it polls takes its registrations with it: left behind, they'd
//! hold room in the table for good, and name a thread that's gone. See §7.70. With more than one CPU only.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::poll::{PollError, PollEvent, poll};
use hermes::smp::cpu_bit;
use hermes::sync::Semaphore;
use hermes::thread::{set_current_cpu_mask, sleep};
use hermes::time::Timeout;

static A: Semaphore = Semaphore::new(0, 1);
static B: Semaphore = Semaphore::new(0, 1);
static ROUND: AtomicU32 = AtomicU32::new(0);
static STARTED: AtomicU32 = AtomicU32::new(0);
static RETURNED: AtomicU32 = AtomicU32::new(0);

fn poller() {
    STARTED.store(ROUND.load(SeqCst), SeqCst);
    let mut events = [PollEvent::semaphore(&A), PollEvent::semaphore(&B)];
    let _ = poll(&mut events, Timeout::Forever);
    RETURNED.fetch_add(1, SeqCst);
}

hermes::thread!(POLLER, stack = 4096, priority = 5, poller);

hermes::ktest! {
    // verifies: HRM-THREAD-005
    fn a_thread_ended_while_polling_leaves_no_registrations() {
        set_current_cpu_mask(cpu_bit(0));
        POLLER.set_cpu_mask(cpu_bit(1));
        // Two each time, in a table of four: by the third, what was left would leave no room.
        for round in 1..=6 {
            ROUND.store(round, SeqCst);
            POLLER.start();
            while STARTED.load(SeqCst) != round {
                core::hint::spin_loop();
            }
            sleep(5);
            POLLER.abort();
            assert!(POLLER.is_finished());
        }
        assert_eq!(RETURNED.load(SeqCst), 0, "a poll ended by an abort returned");
        // All four are this thread's to have.
        static C: Semaphore = Semaphore::new(0, 1);
        static D: Semaphore = Semaphore::new(0, 1);
        let mut events = [
            PollEvent::semaphore(&A),
            PollEvent::semaphore(&B),
            PollEvent::semaphore(&C),
            PollEvent::semaphore(&D),
        ];
        assert_eq!(poll(&mut events, Timeout::Ticks(2)), Err(PollError::TimedOut));
        // And what a give wakes is this thread, not one that's gone.
        A.give();
        let mut events = [PollEvent::semaphore(&A)];
        assert_eq!(poll(&mut events, Timeout::NoWait), Ok(1));
    }
}

hermes::ktest_main!("smp_kill_poll");
