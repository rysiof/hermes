//! verifies: HRM-FATAL-002, HRM-TOOL-001
#![no_std]
#![no_main]

hermes::ktest! {
    fn passes() {}

    fn deliberately_fails() {
        assert_eq!(1, core::hint::black_box(2));
    }

    fn never_reached() {}
}

hermes::ktest_main!("meta");
