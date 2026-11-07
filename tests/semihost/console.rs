//! `CONFIG_SEMIHOST_CONSOLE`: everything printed, the test's own lines among them, goes to the host
//! by semihosting, a byte a call, and QEMU writes it to its standard error. The runner reads that
//! with its standard output, so this passes only if every line got there whole.
#![no_std]
#![no_main]

hermes::ktest! {
    fn its_configured() {
        assert!(cfg!(CONFIG_SEMIHOST_CONSOLE));
    }

    fn lines_get_there_whole() {
        for i in 0..8 {
            hermes::println!("line {i} of the semihosted console");
        }
    }
}

hermes::ktest_main!("semihost_console");
