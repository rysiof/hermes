//! verifies: HRM-TOOL-001
#![no_std]
#![no_main]

hermes::ktest! {
    fn hangs() {
        loop {
            core::hint::spin_loop();
        }
    }
}

hermes::ktest_main!("meta");
