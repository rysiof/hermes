//! Logging with the fewest things around it, with no heap, and with or without threads and queue.
#![no_std]
#![no_main]

hermes::log_module!(bare, Debug);

hermes::ktest! {
    fn logging_needs_no_heap() {
        assert!(!cfg!(CONFIG_HEAP));
        let before = hermes::log::stats();
        hermes::log_info!("no heap here {}", 1);
        assert!(hermes::log::flush());
        let after = hermes::log::stats();
        assert_eq!(after.accepted - before.accepted, 1);
        assert_eq!(after.written - before.written, 1);
    }
}

hermes::ktest_main!("bare");
