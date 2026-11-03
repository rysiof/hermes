//! The smallest sample: a greeting, and what the image knows about the machine it's running on.
//! It builds for every board.
//!
//!     bazel run //samples/hello_world:hello_world_qemu_riscv64
#![no_std]
#![no_main]

use hermes::time::uptime_millis;
use hermes::{Arch, Cpu, ExitCode, boot, hwinfo, print, println};

/// The kernel's port, as Kconfig chose it for the board.
const PORT: &str = if hermes_config::ARCH_SIM {
    "native_sim"
} else if hermes_config::ARCH_ARM32 {
    "Arm"
} else if hermes_config::ARCH_ARM64 {
    "Arm64"
} else if hermes_config::ARCH_RISCV {
    "RISC-V"
} else if hermes_config::ARCH_X86 {
    "x86"
} else if hermes_config::ARCH_X86_64 {
    "x86_64"
} else if hermes_config::ARCH_XTENSA {
    "Xtensa"
} else if hermes_config::ARCH_SPARC {
    "SPARC"
} else if hermes_config::ARCH_MIPS {
    "MIPS"
} else {
    "unknown"
};

/// What the compiler built for. On native_sim that's the host's CPU.
const TARGET: &str = if cfg!(target_arch = "aarch64") {
    "aarch64"
} else if cfg!(target_arch = "arm") {
    "arm"
} else if cfg!(target_arch = "riscv32") {
    "riscv32"
} else if cfg!(target_arch = "riscv64") {
    "riscv64"
} else if cfg!(target_arch = "x86_64") {
    "x86_64"
} else if cfg!(target_arch = "x86") {
    "x86"
} else if cfg!(target_arch = "xtensa") {
    "xtensa"
} else if cfg!(target_arch = "sparc") {
    "sparc"
} else if cfg!(target_arch = "mips") {
    "mips"
} else {
    "unknown"
};

const ENDIAN: &str = if cfg!(target_endian = "big") { "big" } else { "little" };

/// A little more about the Arm CPUs, which Kconfig names.
const CORE: &str = if cfg!(CONFIG_CPU_CORTEX_M0) {
    ", Cortex-M0"
} else if cfg!(CONFIG_CPU_CORTEX_M3) {
    ", Cortex-M3"
} else if cfg!(CONFIG_CPU_CORTEX_M4) {
    ", Cortex-M4"
} else if cfg!(CONFIG_CPU_CORTEX_M7) {
    ", Cortex-M7"
} else if cfg!(CONFIG_CPU_CORTEX_M33) {
    ", Cortex-M33"
} else if cfg!(CONFIG_CPU_CORTEX_M55) {
    ", Cortex-M55"
} else if cfg!(CONFIG_CPU_CORTEX_A7) {
    ", Cortex-A7"
} else if cfg!(CONFIG_CPU_CORTEX_A9) {
    ", Cortex-A9"
} else if cfg!(CONFIG_CPU_CORTEX_A15) {
    ", Cortex-A15"
} else if cfg!(CONFIG_CPU_CORTEX_R52) {
    ", Cortex-R52"
} else {
    ""
};

fn yes_no(on: bool) -> &'static str {
    if on { "yes" } else { "no" }
}

#[cfg(CONFIG_SMP)]
fn cpus_online() -> usize {
    hermes::smp::online_cpus()
}

#[cfg(not(CONFIG_SMP))]
fn cpus_online() -> usize {
    1
}

fn entry() {
    println!("Hello World! This is Hermes.");
    println!("port: {}{}", PORT, CORE);
    println!("target: {}, {}-bit, {} endian", TARGET, usize::BITS, ENDIAN);
    println!(
        "CPUs: {} online, built for up to {}, main is on CPU {}",
        cpus_online(),
        hermes_config::MP_MAX_NUM_CPUS,
        Cpu::cpu_id()
    );
    println!(
        "user mode: {}, floating point: {}",
        yes_no(cfg!(CONFIG_USERSPACE)),
        yes_no(cfg!(CONFIG_FPU))
    );
    println!("ticks per second: {}", hermes_config::SYS_CLOCK_TICKS_PER_SEC);
    println!("boot: {:?}", boot::reason());

    let mut id = [0u8; 16];
    match hwinfo::device_id(&mut id) {
        Ok(len) => {
            print!("device id:");
            for byte in &id[..len] {
                print!(" {:02x}", byte);
            }
            println!();
        }
        Err(error) => println!("device id: none ({:?})", error),
    }

    println!("uptime: {} ms", uptime_millis());
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
