//! Maintenance is the kernel's: invalidating is how to lose anyone's data, and an instruction cache's
//! contents are worth having some say over. Each of these has to fault in user mode. That's the port's
//! to get right by leaving things alone, and it's a thing QEMU really does check, but for `wbinvd`:
//! on QEMU 10.1, at CPL 3, that does nothing and carries on, where hardware raises #GP. So on x86 this
//! checks `mov cr0`, which turns caches off, and nothing else: `clflush` is for anyone there, as it loses
//! nothing. And `fence.i`, on RISC-V, is for anyone too.
#![no_std]
#![no_main]

use hermes::domain::MemDomain;
use hermes::thread::{Thread, ThreadEnd};

static DOMAIN: MemDomain = MemDomain::new();

fn invalidates() {
    // Its own stack, which it's allowed: a fault has to be from the operation, not the address.
    let own = 0u32;
    let address = &raw const own as usize;
    let _ = address;
    // SAFETY: meant to fault.
    #[allow(unused_unsafe)] // Only some CPUs have anything to run here.
    unsafe {
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("dc ivac, {}", in(reg) address);
        #[cfg(all(target_arch = "arm", any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R)))]
        core::arch::asm!("mcr p15, 0, {}, c7, c6, 1", in(reg) address);
        #[cfg(all(target_arch = "arm", CONFIG_CPU_CORTEX_M))]
        (0xe000_ef5c as *mut usize).write_volatile(address);
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        core::arch::asm!(".insn i 0x0f, 2, x0, {}, 0", in(reg) address);
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!("mov cr0, {}", in(reg) 1u64 << 30);
        #[cfg(target_arch = "x86")]
        core::arch::asm!("mov cr0, {}", in(reg) 1u32 << 30);
        #[cfg(target_arch = "xtensa")]
        hermes_xtensa_probe_dhi(address);
    }
    hermes::user::exit(0xbad);
}

// `dhi`, by the port, as there's no asm! on Xtensa. `dhwbi` writes back first, so loses nothing, and
// is anyone's, as `clflush` is on x86.
#[cfg(target_arch = "xtensa")]
unsafe extern "C" {
    fn hermes_xtensa_probe_dhi(address: usize);
}

fn cleans() {
    // Its own stack, which it's allowed: a fault has to be from the operation, not the address.
    let own = 0u32;
    let address = &raw const own as usize;
    let _ = address;
    // SAFETY: meant to fault.
    #[allow(unused_unsafe)] // Only some CPUs have anything to run here.
    unsafe {
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("dc civac, {}", in(reg) address);
        #[cfg(all(target_arch = "arm", any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R)))]
        core::arch::asm!("mcr p15, 0, {}, c7, c14, 1", in(reg) address);
        #[cfg(all(target_arch = "arm", CONFIG_CPU_CORTEX_M))]
        (0xe000_ef70 as *mut usize).write_volatile(address);
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        core::arch::asm!(".insn i 0x0f, 2, x0, {}, 2", in(reg) address);
    }
    hermes::user::exit(0xbad);
}

fn invalidates_instructions() {
    // SAFETY: meant to fault.
    #[allow(unused_unsafe)] // Only some CPUs have anything to run here.
    unsafe {
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("ic iallu");
        #[cfg(all(target_arch = "arm", any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R)))]
        core::arch::asm!("mcr p15, 0, {}, c7, c5, 0", in(reg) 0);
        #[cfg(all(target_arch = "arm", CONFIG_CPU_CORTEX_M))]
        (0xe000_ef50 as *mut u32).write_volatile(0);
    }
    hermes::user::exit(0xbad);
}

hermes::user_thread!(
    T_INVALIDATES,
    stack = 4096,
    domain = &DOMAIN,
    priority = 10,
    invalidates
);
hermes::user_thread!(T_CLEANS, stack = 4096, domain = &DOMAIN, priority = 10, cleans);
hermes::user_thread!(
    T_INSTRUCTIONS,
    stack = 4096,
    domain = &DOMAIN,
    priority = 10,
    invalidates_instructions
);

fn expect_fault(thread: &'static Thread) {
    thread.start();
    thread.join();
    let end = thread.end().unwrap();
    assert!(matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
}

hermes::ktest! {
    fn invalidating_data_is_for_the_kernel() {
        expect_fault(&T_INVALIDATES);
    }

    fn cleaning_and_invalidating_data_is_for_the_kernel() {
        if !cfg!(any(target_arch = "x86", target_arch = "x86_64", target_arch = "xtensa")) {
            expect_fault(&T_CLEANS);
        }
    }

    fn invalidating_instructions_is_for_the_kernel() {
        if cfg!(target_arch = "aarch64") || cfg!(target_arch = "arm") {
            expect_fault(&T_INSTRUCTIONS);
        }
    }
}

hermes::ktest_main!("cache_user");
