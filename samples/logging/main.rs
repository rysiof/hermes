//! Logging, on any board with room for it: modules that each have a level, filtering when compiling
//! and again at run time, messages from an interrupt handler, and a hex dump of a packet.
//!
//! One program, built three ways. `logging` queues messages for a thread of the log's own, which is
//! the default. `logging_immediate` writes each from the call itself. `logging_binary` leaves the
//! format strings out of the image and prints frames, which `tools/log_decode` turns back into text.
//!
//!     bazel run //samples/logging:logging_qemu_riscv64
//!     bazel run //samples/logging:logging_binary_qemu_riscv64 > console.txt
//!     tools/log_decode/log_decode.py decode --elf bazel-bin/samples/logging/logging_binary_qemu_riscv64.elf console.txt
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
// Cortex-M0 and RV32E can't add atomically by themselves, and this does it for them.
use hermes::log::{self, Threshold};
use hermes::thread::sleep;
use hermes::{ExitCode, hex, irq, log_debug, log_error, log_info, log_warn, println};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

// This file's module: everything is compiled in, as `prj.conf` allows debug.
hermes::log_module!(app, Debug);

/// A module that never needs debug messages, so they aren't in the image at all.
mod sensor {
    hermes::log_module!(sensor, Info);

    pub fn read(value: u32) {
        hermes::log_debug!("raw value {:#x}", value);
        hermes::log_info!("reading {}", value);
        if value > 40 {
            hermes::log_warn!("reading {} is over 40", value);
        }
    }
}

/// A module that's quiet unless something's wrong.
mod radio {
    hermes::log_module!(radio, Warn);

    pub fn send(bytes: usize) {
        hermes::log_info!("sending {} bytes", bytes);
        if bytes > 32 {
            hermes::log_error!("{} bytes is too many for one frame", bytes);
        }
    }
}

/// How many times an argument was worked out, which a message filtered out doesn't do.
static EVALUATED: AtomicU32 = AtomicU32::new(0);

fn expensive() -> u32 {
    EVALUATED.fetch_add(1, SeqCst);
    42
}

/// A frame as a radio might send it: a flag, a header, some text, a checksum and a flag.
const PACKET: &[u8] = b"\x7eHRM\x01\x00\x19measured 21.5 C at node 7\x9a\x3c\x7e";

static HANDLED: AtomicBool = AtomicBool::new(false);

fn on_interrupt() {
    log_info!("from the interrupt handler");
    HANDLED.store(true, SeqCst);
}

/// Logs bytes 16 a line: their offset, each as hex, and those that are printable as text.
fn hexdump(title: &str, bytes: &[u8]) {
    log_info!("{}: {} bytes", title, bytes.len());
    for (row, chunk) in bytes.chunks(16).enumerate() {
        // Three places a byte, as "7f ", and a short line padded to a whole one.
        let mut digits = [b' '; 16 * 3];
        let mut text = [b' '; 16];
        for (index, &byte) in chunk.iter().enumerate() {
            digits[index * 3] = hex::digit(byte >> 4);
            digits[index * 3 + 1] = hex::digit(byte & 0xf);
            text[index] = if byte.is_ascii_graphic() || byte == b' ' {
                byte
            } else {
                b'.'
            };
        }
        // Only ASCII went in, so these can't fail.
        let digits = core::str::from_utf8(&digits).unwrap_or("?");
        let text = core::str::from_utf8(&text[..chunk.len()]).unwrap_or("?");
        log_info!("  {:04x}  {}|{}|", row * 16, digits, text);
    }
}

/// Each module, and its level now.
fn show_levels() {
    for name in ["app", "sensor", "radio"] {
        println!("  {:<6} {:?}", name, log::level(name).unwrap_or(Threshold::Off));
    }
}

/// Starts a part of the sample. Whatever was logged before has to be out first, or with the
/// default deferred mode, it would come after this.
fn part(title: &str) {
    log::flush();
    println!("-- {}", title);
}

fn entry() {
    let mode = if cfg!(CONFIG_LOG_DICTIONARY_SUPPORT) {
        "binary"
    } else if cfg!(CONFIG_LOG_MODE_IMMEDIATE) {
        "immediate"
    } else {
        "deferred"
    };
    println!("Hermes logging sample, {} mode", mode);

    part("every level, from one module");
    log_error!("an error");
    log_warn!("a warning");
    log_info!("some information");
    log_debug!("a detail, value {}", 7);

    part("modules declared at different levels");
    show_levels();
    sensor::read(12);
    sensor::read(45);
    radio::send(16);
    radio::send(64);

    part("app turned down to warnings at run time");
    log::set_level("app", Threshold::Warn);
    log_info!("not shown: {}", expensive());
    log_warn!("shown: {}", expensive());
    log::flush();
    println!("  the argument was worked out {} time", EVALUATED.load(SeqCst));
    // Asking for more than a module was declared with gets what it was declared with.
    let sensor = log::set_level("sensor", Threshold::Debug);
    println!("  sensor asked for Debug, got {:?}", sensor.unwrap_or(Threshold::Off));
    log::set_level("radio", Threshold::Off);
    show_levels();
    sensor::read(50);
    radio::send(100);
    log::set_level("app", Threshold::Debug);
    log::set_level("radio", Threshold::Warn);

    part("from an interrupt");
    irq::connect(irq::SOFT_LINE, 1, on_interrupt).unwrap();
    log_info!("raising it");
    irq::raise_soft();
    while !HANDLED.load(SeqCst) {
        sleep(1);
    }
    log_info!("handled");

    part("a hex dump");
    hexdump("packet", PACKET);

    part("totals");
    let stats = log::stats();
    println!(
        "  accepted {}, dropped {}, written {}",
        stats.accepted, stats.dropped, stats.written
    );
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
