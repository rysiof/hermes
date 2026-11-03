//! The app store of `ram.rs`, with nothing built into the image: the host puts the manifest and the
//! packages on an SD card before the machine starts, and they're loaded from there.
//!
//!     bazel test //samples/app_store:app_store_sd_test
#![no_std]
#![no_main]

extern crate alloc;

mod protocol;
mod store;

use hermes::{ExitCode, fs, println, storage};

fn entry() {
    println!("Hermes app store sample, on an SD card");
    fs::mount("sd", storage::sd_card().unwrap()).unwrap();
    store::run("/sd/APPS");
    drop(fs::unmount("sd").unwrap());
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
