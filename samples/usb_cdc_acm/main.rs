//! A USB serial port, as Zephyr's `cdc_acm` sample: the device's CDC ACM class, with a thread that answers
//! each line in capitals. Its host here is the virtual bus's, in the same image, using the host side's own
//! class drivers, so the sample runs on any board; tests/usbd runs the same device in one QEMU with the host
//! of docs/DESIGN.md §7.44 in another, through QEMU's usb-redir.
//!
//!     bazel run //samples/usb_cdc_acm:usb_cdc_acm_qemu_x86_64
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use hermes::usbd::{self, Identity, Speed};
use hermes::{ExitCode, println};
use hermes_kcore::usb::enumerate::{self, Class};
use hermes_kcore::usb::serial::{LineCoding, start_cdc_acm};
use hermes_kcore::usb::{Pipes, UsbError};

/// The device's application: lines back in capitals.
fn device() {
    let port = usbd::cdc_acm::port();
    let mut buffer = [0u8; 64];
    loop {
        let length = port.read(&mut buffer, 1_000);
        buffer[..length].make_ascii_uppercase();
        let mut sent = 0;
        while sent < length {
            sent += port.write(&buffer[sent..length], 1_000);
        }
    }
}

hermes::thread!(DEVICE, stack = 4096, priority = 10, device);

fn run() -> Result<(), UsbError> {
    usbd::enable(Identity::zephyr(0x0001, "CDC ACM sample"), Speed::High).map_err(|_| UsbError::Controller)?;
    DEVICE.start();

    let mut host = usbd::virtual_bus::host(5_000);
    host.attach(1)?;
    let info = enumerate::describe(&mut host)?;
    println!(
        "host: found {:04x}:{:04x} \"{}\" \"{}\"",
        info.device.vendor,
        info.device.product,
        info.manufacturer.as_str(),
        info.product.as_str()
    );
    let Class::CdcAcm {
        control,
        bulk_in,
        bulk_out,
        max_packet,
    } = enumerate::classify(&info)
    else {
        return Err(UsbError::Unsupported);
    };
    host.configure(1)?;
    println!("host: CDC ACM, bulk {bulk_in:#04x} and {bulk_out:#04x}, {max_packet}-byte packets");
    start_cdc_acm(&mut host, control, LineCoding::default())?;
    let line = usbd::cdc_acm::port().line_coding();
    println!("device: {} baud, {} data bits", line.baud, line.data_bits);

    for text in ["hello from the host\n", "the device answers in capitals\n"] {
        host.bulk_out(bulk_out, text.as_bytes())?;
        let mut answer = Vec::new();
        while !answer.ends_with(b"\n") {
            let mut packet = [0u8; 512];
            let length = host.bulk_in(bulk_in, &mut packet)?;
            answer.extend_from_slice(&packet[..length]);
        }
        println!(
            "host: sent {:?}, got {:?}",
            text.trim_end(),
            core::str::from_utf8(&answer).unwrap_or("?").trim_end()
        );
    }
    Ok(())
}

fn entry() {
    println!("Hermes USB CDC ACM sample");
    match run() {
        Ok(()) => {
            println!("done");
            hermes::exit(ExitCode::Success);
        }
        Err(error) => {
            println!("USB: {error:?}");
            hermes::exit(ExitCode::Failure);
        }
    }
}

hermes::main!(entry);
