//! A fault, dumped on the console. See `common.rs`. In a thread of its own, unless the image has none,
//! so that it's a thread's stack that's dumped.
#![no_std]
#![no_main]

mod common;

#[cfg(CONFIG_MULTITHREADING)]
fn faults() {
    common::faults()
}

/// Less on Armv6-M, whose Cortex-M0 has 16 KiB of RAM in all.
#[cfg(CONFIG_MULTITHREADING)]
const FAULTS_STACK: usize = if cfg!(CONFIG_ARMV6_M_ARMV8_M_BASELINE) { 4096 } else { 8192 };

#[cfg(CONFIG_MULTITHREADING)]
hermes::thread!(FAULTS, stack = FAULTS_STACK, priority = 5, faults);

fn entry() {
    #[cfg(CONFIG_MULTITHREADING)]
    {
        FAULTS.start();
        FAULTS.join();
        hermes::println!("the thread that faults came back");
    }
    #[cfg(not(CONFIG_MULTITHREADING))]
    common::faults();
}

hermes::main!(entry);
