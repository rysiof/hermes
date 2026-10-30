//! An illegal instruction must end in a fatal report on every architecture, rather
//! than a hang or a silent reset.
#![no_std]
#![no_main]

use core::arch::asm;

fn illegal_instruction() {
    // SAFETY: not safe at all, deliberately. It faults and the image ends.
    unsafe {
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        asm!("unimp");
        #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
        asm!("udf #0");
        #[cfg(target_arch = "x86_64")]
        asm!("ud2");
    }
}

hermes::ktest! {
    fn faults() {
        illegal_instruction();
    }
}

hermes::ktest_main!("meta");
