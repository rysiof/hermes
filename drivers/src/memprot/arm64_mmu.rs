//! ARMv8-A MMU at EL1: 4 KiB pages, a 39-bit address space, so three levels. The boot code's
//! coarse map only has to last until this replaces it.

use super::mmu::{self, MmuHardware};
use super::{MemError, MemProtect, Region};
use core::arch::asm;
use hermes_dt::chosen::sram;
#[cfg(not(CONFIG_MMIO_WINDOW))]
use hermes_dt::labels::{pcie, pflash};
use hermes_kcore::pagetable::{Attr, Format, shift_of};

const VALID: u64 = 1 << 0;
const NOT_BLOCK: u64 = 1 << 1;
const ATTR_DEVICE: u64 = 0 << 2;
const ATTR_NORMAL: u64 = 1 << 2;
const AP_EL0: u64 = 1 << 6;
const AP_READ_ONLY: u64 = 1 << 7;
const INNER_SHAREABLE: u64 = 3 << 8;
const ACCESSED: u64 = 1 << 10;
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;
const ADDRESS: u64 = 0x0000_ffff_ffff_f000;
const LAST_LEVEL: usize = 2;

pub struct Vmsa;

impl Format for Vmsa {
    const LEVELS: usize = 3;
    const FIRST_BLOCK_LEVEL: usize = 1;

    fn table_entry(phys: u64) -> u64 {
        phys | VALID | NOT_BLOCK
    }

    fn leaf_entry(phys: u64, level: usize, attr: Attr) -> u64 {
        let kind = if level == LAST_LEVEL { VALID | NOT_BLOCK } else { VALID };
        let normal = ATTR_NORMAL | INNER_SHAREABLE;
        let bits = match attr {
            Attr::KernelCode => normal | AP_READ_ONLY | UXN,
            Attr::KernelReadOnly => normal | AP_READ_ONLY | UXN | PXN,
            Attr::KernelData => normal | UXN | PXN,
            Attr::KernelDevice => ATTR_DEVICE | UXN | PXN,
            Attr::UserCode => normal | AP_READ_ONLY | AP_EL0,
            Attr::UserReadOnly => normal | AP_READ_ONLY | AP_EL0 | UXN | PXN,
            Attr::UserData => normal | AP_EL0 | UXN | PXN,
        };
        phys | kind | bits | ACCESSED
    }

    fn is_table(entry: u64, level: usize) -> bool {
        level < LAST_LEVEL && entry & (VALID | NOT_BLOCK) == VALID | NOT_BLOCK
    }

    fn is_present(entry: u64) -> bool {
        entry & VALID != 0
    }

    fn table_phys(entry: u64) -> u64 {
        entry & ADDRESS
    }

    fn split_entry(entry: u64, level: usize, index: usize) -> u64 {
        let child = level + 1;
        let size = 1u64 << shift_of(Self::LEVELS, child);
        let kind = if child == LAST_LEVEL { NOT_BLOCK } else { 0 };
        ((entry & !ADDRESS) + (entry & ADDRESS) + index as u64 * size) | kind
    }

    fn decode_leaf(entry: u64, _level: usize) -> (u64, Attr) {
        let read_only = entry & AP_READ_ONLY != 0;
        let user = entry & AP_EL0 != 0;
        let attr = match (user, read_only, entry & UXN != 0, entry & PXN != 0) {
            (true, true, false, _) => Attr::UserCode,
            (true, true, true, _) => Attr::UserReadOnly,
            (true, false, _, _) => Attr::UserData,
            (false, true, _, false) => Attr::KernelCode,
            (false, true, _, true) => Attr::KernelReadOnly,
            (false, false, _, _) if entry & ATTR_NORMAL == 0 => Attr::KernelDevice,
            (false, false, _, _) => Attr::KernelData,
        };
        (entry & ADDRESS, attr)
    }
}

#[cfg(not(CONFIG_MMIO_WINDOW))]
const MIB2: usize = 2 * 1024 * 1024;

pub struct Mmu;

impl MmuHardware for Mmu {
    type Format = Vmsa;

    /// Flash, the GIC, the UART, PCI's registers and its memory window, all in one stretch of
    /// 2 MiB blocks up to the end of PCI configuration space. Leaving out what's below it means
    /// a null pointer faults. Only what's in there is reachable at all, by the kernel alone.
    #[cfg(not(CONFIG_MMIO_WINDOW))]
    const DEVICES: &'static [(usize, usize)] = &[(
        pflash::REG_ADDR,
        (pcie::REG_ADDR + pcie::REG_SIZE).next_multiple_of(MIB2) - pflash::REG_ADDR,
    )];
    /// A machine with none of that, whose devicetree says outright where its devices are.
    #[cfg(CONFIG_MMIO_WINDOW)]
    const DEVICES: &'static [(usize, usize)] = &[(
        hermes_dt::labels::mmio_window::REG_ADDR,
        hermes_dt::labels::mmio_window::REG_SIZE,
    )];
    const RAM: (usize, usize) = (sram::REG_ADDR, sram::REG_SIZE);

    fn set_root(root: u64) {
        // SAFETY: every root the kernel makes maps the kernel at the same addresses, so
        // this code keeps running through the switch.
        unsafe {
            asm!(
                "dsb ishst",
                "msr ttbr0_el1, {}",
                "isb",
                "tlbi vmalle1",
                "dsb ish",
                "isb",
                in(reg) root,
                options(nostack),
            )
        };
    }
}

impl MemProtect for Mmu {
    fn init() {
        mmu::init::<Self>();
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
