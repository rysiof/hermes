//! A fault, dumped into `coredump_partition`, and a reboot by the fatal error handler, as an application
//! would have it; then the next boot finds the dump, checks it, and prints it for the host's tools to read,
//! just as the console would have had it. See `common.rs` for what it has to show.
//!
//! The runner's count of CPU resets is the witness that the machine really did reset in between.
//! verifies: HRM-FATAL-002
#![no_std]
#![no_main]

mod common;

use hermes::boot::{self, BootReason};
use hermes::coredump::stored;
use hermes::{ExitCode, ResetKind, println};

fn reboot() -> ! {
    boot::sys_reboot(ResetKind::Warm)
}

fn faults() {
    common::faults()
}

#[cfg(CONFIG_MULTITHREADING)]
/// Less on Armv6-M, whose Cortex-M0 has 16 KiB of RAM in all, a quarter of it kept for the dump.
const FAULTS_STACK: usize = if cfg!(CONFIG_ARMV6_M_ARMV8_M_BASELINE) { 2048 } else { 8192 };

hermes::thread!(FAULTS, stack = FAULTS_STACK, priority = 5, faults);

fn first_boot() {
    // A partition that's never had a dump, or one left from another run, has none to find.
    stored::erase().unwrap();
    assert_eq!(stored::find().unwrap(), None);
    hermes::on_fatal_error(reboot);
    #[cfg(CONFIG_MULTITHREADING)]
    {
        FAULTS.start();
        FAULTS.join();
        println!("the thread that faults came back");
    }
    #[cfg(not(CONFIG_MULTITHREADING))]
    faults();
}

fn after_the_fault() {
    let info = stored::verify().unwrap().expect("a dump, whole, after the fault");
    println!("HERMES-COREDUMP-FROM-STORAGE {} bytes", info.length);
    let mut first = [0; 2];
    assert_eq!(stored::copy(info, 0, &mut first).unwrap(), 2);
    assert_eq!(&first, b"ZE");
    assert!(stored::print(info).unwrap());
    // Once it's been taken off, it's not found again.
    stored::invalidate().unwrap();
    assert_eq!(stored::find().unwrap(), None);
    hermes::exit(ExitCode::Success)
}

fn entry() {
    match boot::reason() {
        BootReason::PowerOn => first_boot(),
        BootReason::SoftwareWarm => after_the_fault(),
        reason => panic!("unexpected boot: {:?}", reason),
    }
}

hermes::main!(entry);
