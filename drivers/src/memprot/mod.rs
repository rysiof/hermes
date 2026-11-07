//! Memory protection hardware, reached through static dispatch: an MMU or MPU, whichever
//! the devicetree's `chosen { hermes,memprot }` names.
//!
//! A *domain* is a set of [`Region`]s user mode may access. The two kinds of hardware keep
//! that very differently. An MPU's few registers are reloaded when a domain becomes active.
//! An MMU has page tables built ahead of time, per domain, and activating one means pointing
//! the CPU at it. Addresses are always identity mapped, so the kernel can reach all memory
//! the same way no matter which domain is active.

pub use hermes_kcore::mem::{Access, Region};

/// The size all regions are multiples of, whatever the hardware could do. Pages on an MMU,
/// and on an MPU it keeps programs and their build rules portable between the two.
pub const GRANULE: usize = 4096;

/// Why the hardware can't do what was asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemError {
    /// More regions than registers.
    TooManyRegions,
    /// The page table pool is empty: see `CONFIG_MMU_TABLE_POOL`.
    OutOfTables,
}

/// Memory protection hardware. Everything but `init` runs with interrupts masked.
pub trait MemProtect {
    /// True if a region takes one register only when it's a naturally aligned power of two,
    /// and those are in short supply, so memory should be laid out with that in mind.
    const SCARCE_POWER_OF_TWO_REGIONS: bool = false;

    /// Turns the hardware on. Runs at boot, on the boot stack.
    fn init();
    /// With `CONFIG_SMP`: as [`MemProtect::init`], for each CPU after the first, which has done the
    /// rest. An MPU's regions and a PMP's entries are those of a domain, and with no domain this has
    /// nothing to do, so only an MMU does, for the kernel's own map.
    fn init_secondary() {}
    /// Prepares for `regions` becoming a domain's whole access, replacing any earlier ones.
    /// Fails without changing the domain if the hardware can't express them.
    fn update_domain(domain: u16, regions: &[Region]) -> Result<(), MemError>;
    /// Forgets a domain. It isn't active, or `deactivate` has been called.
    fn destroy_domain(domain: u16);
    /// Makes a domain's regions the ones in force for user mode.
    fn activate(domain: u16, regions: &[Region]);
    /// Goes back to a state in which no domain is in force.
    fn deactivate();
    /// Sets whether the kernel can run code in a range: loaded drivers need this. Writable
    /// or executable, not both, where the hardware can enforce that.
    fn set_kernel_executable(start: usize, size: usize, executable: bool) -> Result<(), MemError>;
    /// With `CONFIG_SMP` and `CONFIG_USERSPACE`: on a CPU that the one holding the kernel's lock has
    /// interrupted, having just changed a domain, or the kernel's map, that this CPU may be using. Puts
    /// in force here what's now in force for the domain this CPU last activated, or nothing if that's
    /// gone, discarding anything cached of the old, and so off any table about to be reused. With
    /// interrupts masked, without the lock, so it can only read what the driver publishes for it.
    fn reload() {}
    /// After `update_domain`, `destroy_domain` or `set_kernel_executable`, once every CPU that could
    /// have been using what they replaced has called `reload` or `activate`: frees what was replaced.
    fn retire() {}
    /// With MPU_STACK_GUARD or PMP_STACK_GUARD: the size of the stack guard, a power of two that
    /// its start is aligned to. Zero where the hardware doesn't guard stacks.
    const STACK_GUARD_SIZE: usize = 0;
    /// With interrupts masked, at a switch: makes `[start, start + STACK_GUARD_SIZE)`, the bottom of
    /// the stack of the thread about to run, a place the kernel can't touch either, so a thread that
    /// runs into it faults. Zero takes the guard away, as for a user thread, whose kernel stack this
    /// doesn't guard. Replaces the one before, wherever it was.
    fn set_stack_guard(_start: usize) {}
}

#[cfg(CONFIG_ARM_MMU)]
pub mod arm64_mmu;
#[cfg(CONFIG_ARM_AARCH32_MMU)]
pub mod armv7a_mmu;
#[cfg(all(CONFIG_ARM_MPU, not(CONFIG_ARMV8_M_MAINLINE), not(CONFIG_CPU_AARCH32_CORTEX_R)))]
pub mod armv7m_mpu;
#[cfg(all(CONFIG_ARM_MPU, CONFIG_ARMV8_M_MAINLINE))]
pub mod armv8m_mpu;
#[cfg(all(CONFIG_X86_MMU, not(CONFIG_X86_64)))]
pub mod ia32_paging;
#[cfg(any(
    CONFIG_ARM_MMU,
    CONFIG_ARM_AARCH32_MMU,
    CONFIG_X86_MMU,
    CONFIG_RISCV_MMU,
    CONFIG_XTENSA_MMU
))]
mod mmu;
#[cfg(CONFIG_MM)]
pub use mmu::window;
#[cfg(CONFIG_RISCV_PMP)]
pub mod pmp;
#[cfg(all(CONFIG_ARM_MPU, CONFIG_CPU_AARCH32_CORTEX_R))]
pub mod pmsav8r_mpu;
#[cfg(CONFIG_RISCV_MMU)]
pub mod riscv_sv;
#[cfg(CONFIG_ARCH_POSIX_MEMPROT)]
pub mod sim;
#[cfg(all(CONFIG_X86_MMU, CONFIG_X86_64))]
pub mod x86_64_paging;
#[cfg(CONFIG_XTENSA_MMU)]
pub mod xtensa_mmu;

#[cfg(CONFIG_SRAM_REGION_PERMISSIONS)]
macro_rules! memprot_type {
    (riscv_sv, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = riscv_sv::Mmu;
    };
    (riscv_pmp, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = pmp::Pmp;
    };
    (arm_armv7m_mpu, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = armv7m_mpu::Mpu;
    };
    (arm_armv8m_mpu, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = armv8m_mpu::Mpu;
    };
    (arm_armv8r_mpu, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = pmsav8r_mpu::Mpu;
    };
    (arm_armv8_vmsa, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = arm64_mmu::Mmu;
    };
    (arm_armv7a_vmsa, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = armv7a_mmu::Mmu;
    };
    (intel_x86_64_paging, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = x86_64_paging::Paging;
    };
    (intel_ia32_paging, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = ia32_paging::Paging;
    };
    (cdns_xtensa_mmu, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = xtensa_mmu::Mmu;
    };
    (hermes_sim_memprot, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = sim::SimProtection;
    };
}
#[cfg(CONFIG_SRAM_REGION_PERMISSIONS)]
hermes_dt::dt_chosen_memprot!(memprot_type);

/// The image's code and read-only data, which all of user mode can read and run. The linker
/// script lays it out in whole pages.
#[cfg(not(CONFIG_ARCH_POSIX))]
pub fn image_region() -> (usize, usize) {
    unsafe extern "C" {
        // Only the addresses matter, so the type is an opaque placeholder.
        static __text_start: u8;
        static __rodata_end: u8;
    }
    let start = &raw const __text_start as usize;
    (start, &raw const __rodata_end as usize - start)
}

/// On the simulator the host's linker lays out the image, in its own way. There's no real
/// protection, so this is only what system calls check their pointers against.
#[cfg(CONFIG_ARCH_POSIX)]
pub fn image_region() -> (usize, usize) {
    unsafe extern "C" {
        static __executable_start: u8;
        static _edata: u8;
    }
    let start = &raw const __executable_start as usize & !(GRANULE - 1);
    let end = (&raw const _edata as usize).next_multiple_of(GRANULE);
    (start, end - start)
}
