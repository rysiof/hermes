/// What the CPU's control register says, read here so as not to believe the port about it, and what QEMU
/// would have it be: Some for one there is, as on all that have an enable to look at.
fn data_enable_bit() -> Option<bool> {
    #[cfg(target_arch = "aarch64")]
    {
        let sctlr: u64;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mrs {}, sctlr_el1", out(reg) sctlr) };
        Some(sctlr & (1 << 2) != 0)
    }
    #[cfg(all(target_arch = "arm", any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R)))]
    {
        let sctlr: u32;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) sctlr) };
        Some(sctlr & (1 << 2) != 0)
    }
    #[cfg(all(target_arch = "arm", any(CONFIG_CPU_CORTEX_M7, CONFIG_CPU_CORTEX_M55)))]
    {
        // SAFETY: reads CCR.
        Some(unsafe { (0xe000_ed14 as *const u32).read_volatile() } & (1 << 16) != 0)
    }
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        let cr0: u64;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mov {}, cr0", out(reg) cr0) };
        Some(cr0 & (1 << 30) == 0)
    }
    #[cfg(not(any(
        target_arch = "aarch64",
        all(
            target_arch = "arm",
            any(
                CONFIG_CPU_AARCH32_CORTEX_A,
                CONFIG_CPU_AARCH32_CORTEX_R,
                CONFIG_CPU_CORTEX_M7,
                CONFIG_CPU_CORTEX_M55
            )
        ),
        all(target_arch = "x86_64", target_os = "none"),
    )))]
    {
        cache::data_is_enabled()
    }
}

fn instr_enable_bit() -> Option<bool> {
    #[cfg(target_arch = "aarch64")]
    {
        let sctlr: u64;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mrs {}, sctlr_el1", out(reg) sctlr) };
        Some(sctlr & (1 << 12) != 0)
    }
    #[cfg(all(target_arch = "arm", any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R)))]
    {
        let sctlr: u32;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) sctlr) };
        Some(sctlr & (1 << 12) != 0)
    }
    #[cfg(all(target_arch = "arm", any(CONFIG_CPU_CORTEX_M7, CONFIG_CPU_CORTEX_M55)))]
    {
        // SAFETY: reads CCR.
        Some(unsafe { (0xe000_ed14 as *const u32).read_volatile() } & (1 << 17) != 0)
    }
    #[cfg(not(any(
        target_arch = "aarch64",
        all(
            target_arch = "arm",
            any(
                CONFIG_CPU_AARCH32_CORTEX_A,
                CONFIG_CPU_AARCH32_CORTEX_R,
                CONFIG_CPU_CORTEX_M7,
                CONFIG_CPU_CORTEX_M55
            )
        ),
    )))]
    {
        cache::instr_is_enabled()
    }
}
