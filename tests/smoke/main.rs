//! Proves the toolchain end to end: boot, console and exit on every board.
#![no_std]
#![no_main]

use hermes_arch::Cpu;
use hermes_arch_api::{Arch, ExitCode};

fn print(s: &str) {
    for b in s.bytes() {
        Cpu::early_putc(b);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn hermes_boot() -> ! {
    print("HERMES-TEST-BEGIN suite=smoke cases=1\n");
    print("Hello from Hermes\n");
    print("HERMES-CASE name=boot result=PASS\n");
    print("HERMES-TEST-END passed=1 failed=0 skipped=0\n");
    Cpu::exit(ExitCode::Success)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    Cpu::exit(ExitCode::Failure)
}
