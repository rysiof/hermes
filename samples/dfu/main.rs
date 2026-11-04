//! An update, end to end: the bootloader runs this, and a host on the console sends it its next version by
//! MCUmgr's SMP, asks for a test, resets it, and confirms the new version once it's running, which then stays.
//! A version that's never confirmed is reverted at the next boot. Run under `boot/mcuboot`:
//!
//!     bazel test //samples/dfu:dfu_test_qemu_arm64     # with tools/mcumgr as the host, from update.py
//!
//! Whatever runs says what it is first, from its own header in the primary slot, and whether the bootloader
//! will keep it. Then the console is the SMP server's, with "exit" in plain text to end the run.

#![no_std]
#![no_main]

use hermes::dfu::{PRIMARY, mcuboot};
use hermes::{ExitCode, println};

fn entry() {
    let header = mcuboot::read_bank_header(PRIMARY).expect("the bootloader ran this from the primary slot");
    let confirmed = mcuboot::is_img_confirmed().unwrap_or(false);
    println!(
        "dfu: running {}, {}",
        header.version,
        if confirmed { "confirmed" } else { "on trial" }
    );
    if let Ok(images) = mcuboot::images() {
        for image in images.iter().flatten() {
            println!(
                "dfu: slot {} holds {}{}",
                image.slot,
                image.version,
                if image.pending { ", pending" } else { "" }
            );
        }
    }
    println!("dfu: MCUmgr on the console");
    hermes::mcumgr::uart::serve_with(|text| {
        if text == b"exit" {
            println!("dfu: done");
            hermes::exit(ExitCode::Success);
        }
    });
}

hermes::main!(entry);
