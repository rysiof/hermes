//! Logs something other than what its build rule says, to see the harness notice.
#![no_std]
#![no_main]

hermes::log_module!(mismatch, Debug);

hermes::ktest! {
    fn says_the_wrong_thing() {
        hermes::log_info!("this isn't what's expected {}", 1u8);
    }
}

hermes::ktest_main!("mismatch");
