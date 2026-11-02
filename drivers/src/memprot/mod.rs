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
}

#[cfg(CONFIG_MEMPROT_ARM64_MMU)]
pub mod arm64_mmu;
#[cfg(CONFIG_MEMPROT_ARMV7A_MMU)]
pub mod armv7a_mmu;
#[cfg(CONFIG_MEMPROT_ARMV7M_MPU)]
pub mod armv7m_mpu;
#[cfg(CONFIG_MEMPROT_ARMV8M_MPU)]
pub mod armv8m_mpu;
#[cfg(any(
    CONFIG_MEMPROT_ARM64_MMU,
    CONFIG_MEMPROT_ARMV7A_MMU,
    CONFIG_MEMPROT_X86_64_PAGING,
    CONFIG_MEMPROT_RISCV_SV
))]
mod mmu;
#[cfg(CONFIG_MM)]
pub use mmu::window;
#[cfg(CONFIG_MEMPROT_PMP)]
pub mod pmp;
#[cfg(CONFIG_MEMPROT_PMSAV8R_MPU)]
pub mod pmsav8r_mpu;
#[cfg(CONFIG_MEMPROT_RISCV_SV)]
pub mod riscv_sv;
#[cfg(CONFIG_MEMPROT_SIM)]
pub mod sim;
#[cfg(CONFIG_MEMPROT_X86_64_PAGING)]
pub mod x86_64_paging;

#[cfg(not(CONFIG_NO_MEMPROT))]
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
    (hermes_sim_memprot, $node:ident) => {
        /// The hardware named by `chosen { hermes,memprot }`.
        pub type Protection = sim::SimProtection;
    };
}
#[cfg(not(CONFIG_NO_MEMPROT))]
hermes_dt::dt_chosen_memprot!(memprot_type);

/// The image's code and read-only data, which all of user mode can read and run. The linker
/// script lays it out in whole pages.
#[cfg(not(CONFIG_ARCH_SIM))]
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
#[cfg(CONFIG_ARCH_SIM)]
pub fn image_region() -> (usize, usize) {
    unsafe extern "C" {
        static __executable_start: u8;
        static _edata: u8;
    }
    let start = &raw const __executable_start as usize & !(GRANULE - 1);
    let end = (&raw const _edata as usize).next_multiple_of(GRANULE);
    (start, end - start)
}
