//! RISC-V page tables, for a kernel running in supervisor mode: Sv39 on RV64, or Sv48 with
//! `RISCV_MMU_SV48`, and Sv32 on RV32. See
//! `kcore::riscv_sv` for what's in them, and §7.23 of the design for why there are two maps per domain.

use super::mmu::{self, MmuHardware};
use super::{MemError, MemProtect, Region};
use core::arch::asm;
use hermes_dt::chosen::sram;
use hermes_kcore::pagetable::Format;
#[cfg(target_pointer_width = "32")]
use hermes_kcore::riscv_sv::{Sv32 as SvFormat, satp_sv32 as make_satp};
#[cfg(all(target_pointer_width = "64", not(CONFIG_RISCV_MMU_SV48)))]
use hermes_kcore::riscv_sv::{Sv39 as SvFormat, satp_sv39 as make_satp};
#[cfg(CONFIG_RISCV_MMU_SV48)]
use hermes_kcore::riscv_sv::{Sv48 as SvFormat, satp_sv48 as make_satp};

const _: () = assert!(<SvFormat as Format>::LEVELS >= 2);

pub struct Mmu;

/// A hart without the mode asked for leaves `satp` as it was, Bare at first, rather than trapping: the
/// privileged spec's way to probe for it. Then nothing is translated, and nothing is protected, so it
/// isn't a map to go on with.
#[cfg(target_pointer_width = "64")]
fn check_mode(satp: usize) {
    let now: usize;
    // SAFETY: reads a CSR.
    unsafe { asm!("csrr {}, satp", out(reg) now, options(nomem, nostack)) };
    let (wanted, got) = (
        hermes_kcore::riscv_sv::satp_mode(satp as u64),
        hermes_kcore::riscv_sv::satp_mode(now as u64),
    );
    assert!(
        got == wanted,
        "this hart has no satp mode {wanted}, which the kernel's page tables are for"
    );
}

/// Sv32 is the only mode RV32 has.
#[cfg(target_pointer_width = "32")]
fn check_mode(_satp: usize) {}

unsafe extern "C" {
    static __trap_page_start: u8;
    static __trap_page_end: u8;
}

impl MmuHardware for Mmu {
    type Format = SvFormat;

    /// What's left out faults, including null, so what's in here is all the kernel can reach.
    const DEVICES: &'static [(usize, usize)] = &[(
        hermes_dt::chosen::memprot::REG_ADDR,
        hermes_dt::chosen::memprot::REG_SIZE,
    )];
    const RAM: (usize, usize) = (sram::REG_ADDR, sram::REG_SIZE);
    /// Unless there's Svvptc, which bounds for how long, and nothing here looks for.
    #[cfg(CONFIG_MM)]
    const REMEMBERS_ABSENT: bool = true;

    fn set_root(root: u64) {
        let satp = make_satp(root) as usize;
        // SAFETY: only read with interrupts masked, on the way in from user mode, when this isn't running.
        unsafe { (&raw mut hermes_arch::__riscv_kernel_satp).write_volatile(satp) };
        // SAFETY: every root the kernel makes maps the kernel at the same addresses, and the ones this
        // is given for it to run on don't show its code to user mode. Nothing uses ASIDs, so what the
        // last map put in the TLB has to go.
        unsafe { asm!("csrw satp, {}", "sfence.vma", in(reg) satp, options(nostack)) };
        check_mode(satp);
    }

    fn set_user_root(root: u64) {
        // SAFETY: only read on the way to user mode, which can't be happening while interrupts are masked.
        unsafe { (&raw mut hermes_arch::__riscv_user_satp).write_volatile(make_satp(root) as usize) };
    }

    fn trap_code() -> (usize, usize) {
        let start = &raw const __trap_page_start as usize;
        (start, &raw const __trap_page_end as usize - start)
    }

    /// The instruction orders this with earlier writes to tables. An entry can be cached as invalid
    /// here, so it's needed after a new one as much as after a change.
    #[cfg(CONFIG_MM)]
    fn invalidate_page(addr: usize) {
        // SAFETY: changes nothing but what the TLB holds.
        unsafe { asm!("sfence.vma {}, zero", in(reg) addr, options(nostack)) };
    }

    /// By address, this is only promised to do leaves.
    #[cfg(CONFIG_MM)]
    fn invalidate_walks(_addr: usize) {
        // SAFETY: as above.
        unsafe { asm!("sfence.vma", options(nostack)) };
    }
}

impl MemProtect for Mmu {
    fn init() {
        mmu::init::<Self>();
    }

    /// The kernel's map, on another hart, with SMP under the firmware.
    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        mmu::init_secondary::<Self>();
    }

    /// As the other MMUs', though with no user mode here nothing has a domain to be shot down from.
    #[cfg(CONFIG_SMP)]
    fn reload() {
        mmu::reload::<Self>();
    }

    #[cfg(CONFIG_SMP)]
    fn retire() {
        mmu::retire::<Self>();
    }

    fn update_domain(domain: u16, regions: &[Region]) -> Result<(), MemError> {
        mmu::update_domain::<Self>(domain, regions)
    }

    fn destroy_domain(domain: u16) {
        mmu::destroy_domain::<Self>(domain);
    }

    fn activate(domain: u16, _regions: &[Region]) {
        mmu::activate::<Self>(domain);
    }

    fn deactivate() {
        mmu::deactivate::<Self>();
    }

    fn set_kernel_executable(start: usize, size: usize, executable: bool) -> Result<(), MemError> {
        mmu::set_kernel_executable::<Self>(start, size, executable)
    }
}
