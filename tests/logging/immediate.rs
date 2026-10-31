//! `CONFIG_LOG_MODE_IMMEDIATE`: messages reach backends before the call returns, from anywhere.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::log::{self, Body, memory};
use hermes::{irq, log_info, time};

hermes::log_module!(immediate, Debug);

static HANDLED: AtomicBool = AtomicBool::new(false);

fn on_soft() {
    log_info!("from an interrupt");
    HANDLED.store(true, SeqCst);
}

fn next_message(buffer: &mut [u8; log::MAX_RECORD]) -> (bool, &str) {
    let len = memory::read(buffer).expect("the message should be there already");
    let record = log::decode(&buffer[..len]).unwrap();
    match record.body {
        Body::Text { message, .. } => (record.header.from_isr, message),
        _ => panic!(),
    }
}

hermes::ktest! {
    fn a_message_is_written_before_the_call_returns() {
        memory::clear();
        let mut buffer = [0; log::MAX_RECORD];
        log_info!("right now {}", 1);
        // No flush, no sleep, nothing to give another thread a chance.
        assert_eq!(next_message(&mut buffer), (false, "right now 1"));
    }

    fn so_it_is_from_an_interrupt() {
        memory::clear();
        let mut buffer = [0; log::MAX_RECORD];
        irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
        irq::raise_soft();
        let deadline = time::now() + 5000;
        while !HANDLED.load(SeqCst) {
            assert!(time::now() < deadline);
            core::hint::spin_loop();
        }
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(next_message(&mut buffer), (true, "from an interrupt"));
    }

    fn nothing_can_overflow() {
        let before = log::stats();
        for _ in 0..1000 {
            log_info!("a lot of these");
        }
        let after = log::stats();
        assert_eq!(after.accepted - before.accepted, 1000);
        assert_eq!(after.written - before.written, 1000);
        assert_eq!(after.dropped, 0);
        assert!(log::flush());
    }
}

hermes::ktest_main!("immediate");
