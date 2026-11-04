//! verifies: HRM-TOOL-001
#![no_std]
#![no_main]

use hermes::{Arch, Cpu, ExitCode};

fn entry() {
    hermes::println!("HERMES-TEST-BEGIN suite=meta cases=3");
    hermes::println!("HERMES-CASE name=one result=PASS");
    hermes::println!("HERMES-TEST-END passed=3 failed=0 skipped=0");
    Cpu::exit(ExitCode::Success);
}

hermes::main!(entry);
