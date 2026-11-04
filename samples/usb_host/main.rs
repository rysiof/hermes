//! A USB host on the board's xHCI controller, with what QEMU plugs into it:
//!
//! A hub on the first root port, with a keyboard and a USB stick behind it, and a USB serial port on a root
//! port of its own. Each is found, given an address and its configuration, and listed with what it says it
//! is. The stick, which the host put a FAT filesystem and a file on, is mounted: its root is listed, the
//! host's file read, and a file of its own written, read back and removed.
//!
//! Ports are the controller's numbers: `qemu-xhci` has its USB 3 ports first, 1 to 4, and its USB 2 ports
//! 5 to 8, so what QEMU's command line calls port 1 is 5 here for a USB 2 device. A device behind a hub
//! is the hub's port, then its own, as `5.2`.
//!
//!     bazel run //samples/usb_host:usb_host_qemu_x86_64
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use hermes::fs;
use hermes::usb::{self, ClassKind, UsbError};
use hermes::{ExitCode, println};

enum Error {
    Usb(UsbError),
    Fs(fs::FsError),
    Storage(hermes::storage::StorageError),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Usb(error) => write!(f, "USB: {error:?}"),
            Error::Fs(error) => write!(f, "filesystem: {error:?}"),
            Error::Storage(error) => write!(f, "disk: {error:?}"),
        }
    }
}

impl From<UsbError> for Error {
    fn from(error: UsbError) -> Self {
        Error::Usb(error)
    }
}

impl From<fs::FsError> for Error {
    fn from(error: fs::FsError) -> Self {
        Error::Fs(error)
    }
}

impl From<hermes::storage::StorageError> for Error {
    fn from(error: hermes::storage::StorageError) -> Self {
        Error::Storage(error)
    }
}

/// The hub ports between a device and the root, as `1.2`.
fn path(root_port: u8, route: u32) -> String {
    let mut path = format!("{root_port}");
    let mut route = route;
    while route != 0 {
        path += &format!(".{}", route & 0xf);
        route >>= 4;
    }
    path
}

fn run() -> Result<(), Error> {
    // Devices behind a hub are found once the hub is, so wait for the last of them.
    usb::wait_for(ClassKind::Hub, 0, 10_000)?;
    usb::wait_for(ClassKind::Keyboard, 0, 10_000)?;
    usb::wait_for(ClassKind::MassStorage, 0, 10_000)?;
    usb::wait_for(ClassKind::Serial, 0, 10_000)?;
    println!("controller: {}", usb::controller()?);

    let mut devices = alloc::vec::Vec::new();
    usb::for_each_device(|device| devices.push(*device))?;
    // By where they are, which is the same every run, rather than by the order they were found in.
    devices.sort_by_key(|device| (device.route != 0, path(device.root_port, device.route)));
    println!("{} devices:", devices.len());
    for device in &devices {
        println!(
            "  {:<5} {:04x}:{:04x} {:>5} speed  {:<14} {}",
            path(device.root_port, device.route),
            device.info.device.vendor,
            device.info.device.product,
            device.speed.name(),
            usb::class_name(device.class),
            device.info.product.as_str(),
        );
    }

    let disk = usb::disk(0)?;
    let size = hermes::storage::BlockDevice::sector_count(&disk) * 512;
    println!("stick: {} MiB", size >> 20);
    fs::mount("usb", disk)?;
    println!("mounted at /usb");
    for entry in fs::read_dir("/usb")? {
        println!("  {:<12} {:>5} bytes", entry.name(), entry.size);
    }
    let readme = fs::read("/usb/README.TXT")?;
    println!(
        "README.TXT: {}",
        core::str::from_utf8(&readme).unwrap_or("?").trim_end()
    );
    fs::write("/usb/HERMES.TXT", b"written over USB\n")?;
    let back = fs::read("/usb/HERMES.TXT")?;
    println!("HERMES.TXT: {}", core::str::from_utf8(&back).unwrap_or("?").trim_end());
    fs::remove_file("/usb/HERMES.TXT")?;
    drop(fs::unmount("usb")?);
    println!("unmounted");
    Ok(())
}

fn entry() {
    println!("Hermes USB host sample");
    match run() {
        Ok(()) => {
            println!("done");
            hermes::exit(ExitCode::Success);
        }
        Err(error) => {
            println!("failed: {}", error);
            hermes::exit(ExitCode::Failure);
        }
    }
}

hermes::main!(entry);
