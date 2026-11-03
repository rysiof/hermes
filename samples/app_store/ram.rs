//! An app store, on every board with user mode. Apps and services are installed as files on a
//! filesystem, here in RAM, and run from there: a manifest says what to start, what may be restarted
//! when it crashes, and which service a newer version replaces, which it does while an app is using it.
//! `sd.rs` is the same, with the files put on an SD card by the host before it starts.
//!
//!     bazel run //samples/app_store:app_store_qemu_riscv64
#![no_std]
#![no_main]

extern crate alloc;

mod protocol;
mod store;

use hermes::{ExitCode, fs, println, storage};

fn entry() {
    println!("Hermes app store sample, on a RAM disk");
    let mut disk = storage::ram_disk(1024 * 1024);
    fs::format(&mut disk).unwrap();
    fs::mount("ram", disk).unwrap();
    store::install("/ram/APPS", include_str!("manifest.json"));
    store::run("/ram/APPS");
    drop(fs::unmount("ram").unwrap());
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
