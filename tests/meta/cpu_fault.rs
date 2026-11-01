//! An illegal instruction must end in a fatal report on every architecture, rather
//! than a hang or a silent reset.
#![no_std]
#![no_main]

#[cfg(any(target_arch = "riscv32", target_arch = "riscv64", target_arch = "arm", target_arch = "aarch64", target_arch = "x86_64", target_arch = "x86"))]
use core::arch::asm;

/// Stable Rust has no `asm!` for this architecture, but nothing's to stop it running data.
#[cfg(any(target_arch = "mips", target_arch = "sparc"))]
fn illegal_instruction() {
    /// Not an instruction, in the opcode space that's reserved: on SPARC, all zeros is `unimp`.
    static NOT_CODE: [u32; 2] = [if cfg!(target_arch = "sparc") { 0 } else { 0xffff_ffff }; 2];
    // SAFETY: not safe at all, deliberately. It faults and the image ends.
    unsafe {
        let run: extern "C" fn() = core::mem::transmute(NOT_CODE.as_ptr());
        run();
    }
}

#[cfg(not(any(target_arch = "mips", target_arch = "sparc")))]
fn illegal_instruction() {
    // SAFETY: not safe at all, deliberately. It faults and the image ends.
    unsafe {
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        asm!("unimp");
        #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
        asm!("udf #0");
        #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
        asm!("ud2");
    }
}

hermes::ktest! {
    fn faults() {
        illegal_instruction();
    }
}

hermes::ktest_main!("meta");
