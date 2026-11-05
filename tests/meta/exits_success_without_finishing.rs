//! verifies: HRM-TOOL-001
#![no_std]
#![no_main]

use hermes::{Arch, Cpu, ExitCode};

fn entry() {
    hermes::println!("HERMES-TEST-BEGIN suite=meta cases=1");
    hermes::println!("HERMES-CASE name=one result=PASS");
    Cpu::exit(ExitCode::Success);
}

hermes::main!(entry);
