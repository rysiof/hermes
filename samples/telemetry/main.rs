//! A sensor being counted, with its statistics read in two ways: the kernel logs them all every
//! 200 ms, through the system work queue, and a loaded app reads them through the telemetry
//! service, printing what it asks for.
//!
//!     bazel run //samples/telemetry:telemetry_qemu_riscv64
#![no_std]
#![no_main]

use hermes::thread::sleep;
use hermes::{Arch, Cpu, ExitCode, irq, log, log_info, log_warn, println, stat_inc, stat_set};

hermes::log_module!(sensor, Info);

hermes::stats_group!(SENSOR, "sensor", {
    readings: counter,
    latest: gauge,
});

const READINGS: u32 = 10;

fn on_interrupt() {
    stat_inc!(SENSOR::readings);
}

fn entry() {
    irq::connect(irq::SOFT_LINE, 1, on_interrupt).unwrap();
    for reading in 1..=READINGS {
        irq::raise_soft();
        stat_set!(SENSOR::latest, reading * 10);
        log_info!("reading {}", reading * 10);
        if reading == READINGS {
            log_warn!("that's all, after {} readings", SENSOR::readings.get());
        }
        sleep(100);
    }
    irq::disconnect(irq::SOFT_LINE);
    log::flush();
    println!("done");
    Cpu::exit(ExitCode::Success);
}

hermes::main!(entry);
