//! Logging in an image with no threads: the main loop takes the log thread's place.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::log::{self, Body, Threshold, memory};
use hermes::time::{self, sleep};
use hermes::{irq, log_error, log_info};
use hermes_kcore::log::queue::Queue;

hermes::log_module!(single, Debug);

static HANDLED: AtomicBool = AtomicBool::new(false);

fn on_soft() {
    log_info!("from an interrupt");
    HANDLED.store(true, SeqCst);
}

fn count_messages() -> usize {
    let mut buffer = [0; log::MAX_RECORD];
    let mut messages = 0;
    while memory::read(&mut buffer).is_some() {
        messages += 1;
    }
    messages
}

hermes::ktest! {
    fn there_are_no_threads_here() {
        assert!(!cfg!(CONFIG_MULTITHREADING));
    }

    fn nothing_moves_until_the_main_loop_says_so() {
        log_info!("waiting {}", 1);
        log_error!("waiting {}", 2);
        sleep(5);
        assert_eq!(count_messages(), 0);
        assert_eq!(log::process(), 2);
        let mut buffer = [0; log::MAX_RECORD];
        let len = memory::read(&mut buffer).unwrap();
        let record = log::decode(&buffer[..len]).unwrap();
        assert_eq!(record.header.thread, 0);
        assert!(matches!(record.body, Body::Text { message: "waiting 1", .. }));
        assert_eq!(count_messages(), 1);
        assert_eq!(log::process(), 0);
    }

    fn interrupts_can_log_for_the_main_loop_to_write() {
        irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
        irq::raise_soft();
        let deadline = time::now() + 5000;
        while !HANDLED.load(SeqCst) {
            assert!(time::now() < deadline);
            core::hint::spin_loop();
        }
        irq::disconnect(irq::SOFT_LINE);
        assert!(log::flush());
        let mut buffer = [0; log::MAX_RECORD];
        let len = memory::read(&mut buffer).unwrap();
        let record = log::decode(&buffer[..len]).unwrap();
        assert!(record.header.from_isr);
        assert!(matches!(record.body, Body::Text { message: "from an interrupt", .. }));
    }

    fn filters_work_as_ever() {
        log::set_level("single", Threshold::Error);
        log_info!("no");
        log_error!("yes");
        log::set_level("single", Threshold::Debug);
        assert_eq!(log::process(), 1);
        assert_eq!(count_messages(), 1);
    }

    fn overflow_is_exact() {
        while time::now() < 200 {
            sleep(1);
        }
        log::process();
        count_messages();
        let text = "0123456789";
        let cost = Queue::<1>::cost(1 + 1 + 2 + 1 + "single".len() + text.len());
        let room = hermes_config::LOG_BUFFER_SIZE as usize / cost;
        let before = log::stats();
        for _ in 0..room + 3 {
            log_info!("{}", text);
        }
        let after = log::stats();
        assert_eq!(after.accepted - before.accepted, room as u64);
        assert_eq!(after.dropped - before.dropped, 3);
        // All of it, and then the report.
        assert_eq!(log::process(), room + 1);
    }
}

hermes::ktest_main!("single");
