//! verifies: HRM-MPU-008
//! A user thread's domain, put in force and taken out again, leaves the null pointer's region where it was:
//! a read through a null pointer afterwards, from the kernel, still faults. The address read is
//! `NULL_OFFSET` past null, a field of a struct at null, inside the region and where there's memory to
//! read on the boards here, so that only the region can stop it.
#![no_std]
#![no_main]

use hermes::domain::MemDomain;

static DOMAIN: MemDomain = MemDomain::new();

fn nothing() {}

hermes::user_thread!(USER, stack = 4096, domain = &DOMAIN, priority = 5, nothing);

/// Inside the region, where QEMU's boards have memory: the vector table on Cortex-M, the boot ROM at
/// 0x1000 on RISC-V's `virt`, whose 0 itself is a hole that faults with or without the region.
#[cfg(target_arch = "arm")]
const NULL_OFFSET: usize = 0x10;
#[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
const NULL_OFFSET: usize = 0x1000;

hermes::ktest! {
    fn breaks_the_rule() {
        USER.start();
        USER.join();
        // SAFETY: not at all, deliberately. It faults and the image ends.
        unsafe {
            let _ = core::ptr::null::<u8>().add(NULL_OFFSET).cast::<u32>().read_volatile();
        }
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("memprot");
