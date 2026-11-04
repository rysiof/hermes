//! The pressure policy: the weight of the threads that are ready, of all of them, the most urgent
//! weighing most. The kernel has threads of its own, which count as any other, so what's expected is
//! worked out here from what the kernel says of each thread. See section 7.48 of docs/DESIGN.md.
#![no_std]
#![no_main]

use hermes::cpu_freq::{PSTATES, current, evaluate_now, measure};
use hermes::sync::Semaphore;
use hermes::thread::{ThreadStatus, info};

static GO: Semaphore = Semaphore::new(0, 1);
const LOWEST: u32 = hermes_config::CPU_FREQ_POLICY_PRESSURE_LOWEST_PRIO as u32;

fn waits() {
    let _ = GO.take(hermes::time::Timeout::Forever);
}

hermes::thread!(WAITER, stack = 2048, priority = 10, waits);

/// The policy's measure, as its description has it: the idle thread and the ended weigh nothing.
fn expected() -> u32 {
    let (mut ready, mut all) = (0, 0);
    for index in 0..hermes_config::MAX_THREADS as usize {
        let Some(thread) = info(index) else { continue };
        let priority = u32::from(thread.priority);
        if thread.status == ThreadStatus::Exited || priority > LOWEST {
            continue;
        }
        all += LOWEST + 1 - priority;
        if thread.is_current || thread.status == ThreadStatus::Ready {
            ready += LOWEST + 1 - priority;
        }
    }
    ready * 100 / all
}

fn state_for(percent: u32) -> usize {
    PSTATES
        .iter()
        .position(|s| percent >= u32::from(s.load_threshold))
        .unwrap_or(PSTATES.len() - 1)
}

hermes::ktest! {
    fn the_measure_is_the_ready_threads_share_of_the_weight() {
        let before = measure();
        assert_eq!(before, expected());
        assert!(before > 0, "the thread asking is ready");
        evaluate_now();
        assert_eq!(current(), Some(state_for(before)));
    }

    fn an_urgent_thread_waiting_takes_pressure_off_and_ending_gives_it_back() {
        let before = measure();
        WAITER.start();
        // It runs at once, being more urgent, and waits, weighing 21 that isn't ready.
        let waiting = measure();
        assert_eq!(waiting, expected());
        assert!(waiting < before, "{} with it waiting, {} before", waiting, before);
        evaluate_now();
        assert_eq!(current(), Some(state_for(waiting)));
        GO.give();
        WAITER.join();
        assert_eq!(measure(), before);
    }
}

hermes::ktest_main!("cpu_freq_pressure");
