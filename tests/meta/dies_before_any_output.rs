#![no_std]
#![no_main]

use hermes::{Arch, Cpu, ExitCode};

fn entry() {
    Cpu::exit(ExitCode::Success);
}

hermes::main!(entry);
