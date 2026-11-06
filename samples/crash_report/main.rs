//! A device that crashes, reboots itself, and reports the crash on the boot after: a core dump kept in
//! flash that lives in retained RAM, and a count of crashes in a retention area, both of which a warm
//! reset leaves alone.
//!
//!     bazel run //samples/crash_report:crash_report_qemu_riscv64
//!
//! The report is printed as Zephyr's tools read it, so with the console saved to a file:
//!
//!     python3 tools/coredump/coredump_decode.py console.log --bin dump.bin
//!     python3 third_party/zephyr_coredump/coredump_gdbserver.py bazel-bin/samples/crash_report/crash_report_bin dump.bin
//!     gdb bazel-bin/samples/crash_report/crash_report_bin -ex "target remote :1234" -ex bt
#![no_std]
#![no_main]

extern crate alloc;

use hermes::boot::{self, BootReason};
use hermes::coredump::stored;
use hermes::{ExitCode, ResetKind, hwinfo, println, retention};
use hermes_kcore::coredump::parse::{Block, parse};
use hermes_kcore::coredump::{reason, stack_pointer, target};

/// The crash, as a bug would have it: an instruction that isn't one.
#[inline(never)]
fn parse_reading(_reading: &[u8]) -> u32 {
    // SAFETY: never returns, as the fault it raises is fatal.
    unsafe {
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        core::arch::asm!("unimp", options(noreturn));
        #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
        core::arch::asm!("udf #0", options(noreturn));
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        core::arch::asm!("ud2", options(noreturn));
    }
}

/// What the fatal error handler does once the report is kept: start again, keeping retained RAM.
fn reboot() -> ! {
    boot::sys_reboot(ResetKind::Warm)
}

fn crashes() -> retention::Retention {
    retention::get("crashes").expect("the overlay has the area")
}

fn crash_count() -> u32 {
    let area = crashes();
    let mut count = [0; 4];
    if area.is_valid() == Ok(true) {
        area.read(0, &mut count).unwrap();
    }
    u32::from_le_bytes(count)
}

fn first_boot() {
    let waiting = stored::find().unwrap().is_some();
    println!(
        "Boot 1: power on, with {} crash report waiting",
        if waiting { "a" } else { "no" }
    );
    // Nothing from before power came on can be believed.
    stored::erase().unwrap();
    crashes().clear();
    hermes::on_fatal_error(reboot);
    println!("A crash report goes in coredump_partition, and the board reboots itself");
    hermes::console::drain();
    let value = parse_reading(b"21.5C");
    println!("This never prints: {}", value);
}

fn target_name(code: u16) -> &'static str {
    match code {
        target::ARM_CORTEX_M => "Cortex-M",
        target::RISC_V => "RISC-V",
        target::ARM64 => "AArch64",
        target::X86_64 => "x86_64",
        target::X86 => "x86",
        target::XTENSA => "Xtensa",
        _ => "an unknown CPU",
    }
}

/// The PC, from wherever a target's registers keep it.
fn pc_of(code: u16, registers: &[u8]) -> Option<u64> {
    let (index, width) = match (code, registers.len()) {
        (target::ARM_CORTEX_M, _) => (6, 4),
        (target::RISC_V, 132) => (32, 4),
        (target::RISC_V, _) => (32, 8),
        (target::ARM64, _) => (21, 8),
        (target::X86_64, _) => (12, 8),
        // After the vector, the error code and eax to edi.
        (target::X86, _) => (10, 4),
        // After the word of SoC, version and toolchain.
        (target::XTENSA, _) => (1, 4),
        _ => return None,
    };
    let mut word = [0; 8];
    word[..width].copy_from_slice(registers.get(index * width..(index + 1) * width)?);
    Some(u64::from_le_bytes(word))
}

fn after_the_crash() {
    println!(
        "Boot 2: {:?} by {:?}, after a crash",
        boot::reason(),
        hwinfo::reset_cause()
    );
    let Some(info) = stored::verify().unwrap() else {
        println!("No crash report, or a damaged one");
        hermes::exit(ExitCode::Failure)
    };
    let mut report = alloc::vec![0; info.length];
    let length = stored::copy(info, 0, &mut report).unwrap();
    let mut blocks = [None; 8];
    let Some((header, count)) = parse(&report[..length], &mut blocks) else {
        println!("A crash report that doesn't parse");
        hermes::exit(ExitCode::Failure)
    };
    let mut memory = 0;
    let (mut pc, mut sp) = (None, None);
    for block in blocks[..count].iter().flatten() {
        match block {
            Block::Arch { registers, .. } => {
                pc = pc_of(header.target, registers);
                sp = stack_pointer(header.target, registers);
            }
            Block::Memory { bytes, .. } => memory += bytes.len(),
        }
    }
    let what = if header.reason == reason::CPU_EXCEPTION {
        "a CPU exception"
    } else {
        "a panic"
    };
    println!(
        "The report is {} bytes, whole: {} on {}, at pc {:#x}, sp {:#x}, with {} bytes of memory",
        info.length,
        what,
        target_name(header.target),
        pc.unwrap_or(0),
        sp.unwrap_or(0),
        memory
    );
    let crashes_so_far = crash_count() + 1;
    crashes().write(0, &crashes_so_far.to_le_bytes()).unwrap();
    println!("Crashes so far: {}", crash_count());
    println!("For the host's tools:");
    stored::print(info).unwrap();
    stored::invalidate().unwrap();
    println!(
        "The report is cleared: {}",
        if stored::find().unwrap().is_none() { "yes" } else { "no" }
    );
    hermes::exit(ExitCode::Success)
}

fn entry() {
    match boot::reason() {
        BootReason::SoftwareWarm => after_the_crash(),
        _ => first_boot(),
    }
}

hermes::main!(entry);
