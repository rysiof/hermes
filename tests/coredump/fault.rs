//! A fault, dumped on the console. See `common.rs`. In a thread of its own, unless the image has none,
//! so that it's a thread's stack that's dumped.
#![no_std]
#![no_main]

mod common;

#[cfg(CONFIG_MULTITHREADING)]
fn faults() {
    common::faults()
}

#[cfg(CONFIG_MULTITHREADING)]
hermes::thread!(FAULTS, stack = 8192, priority = 5, faults);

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
