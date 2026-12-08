//! An item that returns just as its time runs out isn't held to have overrun: `WORKQUEUE_WORK_TIMEOUT_TEST_HOOK`
//! runs the queue's timeout between each item's return and its thread taking the kernel lock to say so, the
//! window the timer's interrupt could come in. See §7.70.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::thread::sleep;
use hermes::workq::{Work, WorkQueueConfig};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 768 } else { 4096 };

hermes::workqueue!(
    WATCHED,
    stack = THREAD_STACK,
    priority = 10,
    config = WorkQueueConfig {
        work_timeout_ms: 50,
        ..WorkQueueConfig::DEFAULT
    }
);

static RAN: AtomicU32 = AtomicU32::new(0);
static ITEM: Work = Work::new(|| {
    RAN.fetch_add(1, SeqCst);
});

hermes::ktest! {
    fn an_item_that_has_returned_isnt_ended_for_its_time() {
        WATCHED.start();
        for round in 1..=5 {
            ITEM.submit_to(&WATCHED);
            let mut waited = 0;
            while RAN.load(SeqCst) != round {
                sleep(1);
                waited += 1;
                assert!(waited < 500, "the queue stopped after {} items", round - 1);
            }
            assert!(WATCHED.overran().is_none(), "an item that had returned was held to have overrun");
        }
    }
}

hermes::ktest_main!("workq_timeout_race");
