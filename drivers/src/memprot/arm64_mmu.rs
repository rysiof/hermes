//! ARMv8-A MMU at EL1: 4 KiB pages, a 39-bit address space, so three levels. The boot code's
//! coarse map only has to last until this replaces it.

use super::mmu::{self, MmuHardware};
use super::{MemError, MemProtect, Region};
use core::arch::asm;
use hermes_dt::chosen::sram;
#[cfg(not(CONFIG_MMIO_WINDOW))]
use hermes_dt::labels::{pcie, pflash};
use hermes_kcore::pagetable::{Attr, Format, Track, shift_of};

const VALID: u64 = 1 << 0;
const NOT_BLOCK: u64 = 1 << 1;
const ATTR_DEVICE: u64 = 0 << 2;
const ATTR_NORMAL: u64 = 1 << 2;
const AP_EL0: u64 = 1 << 6;
const AP_READ_ONLY: u64 = 1 << 7;
const INNER_SHAREABLE: u64 = 3 << 8;
const ACCESSED: u64 = 1 << 10;
/// "This is writable, as soon as anything writes it, whatever `AP_READ_ONLY` says." Hardware without
/// FEAT_HAFDBS, or with its use not turned on, takes no notice of it, and takes the write's fault.
const DIRTY_BY_HARDWARE: u64 = 1 << 51;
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

    /// Its `ACCESSED` is the hardware's, which either sets it (FEAT_HAFDBS) or faults for that to be
    /// done. A page that's writable and not been written says read-only, the same both ways: the bit
    /// below says it needn't stay so.
    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64 {
        let mut entry = Self::leaf_entry(phys, LAST_LEVEL, attr);
        if matches!(attr, Attr::KernelData | Attr::KernelDevice | Attr::UserData) {
            entry |= DIRTY_BY_HARDWARE;
            if !track.dirty {
                entry |= AP_READ_ONLY;
            }
        }
        if !track.accessed {
            entry &= !ACCESSED;
        }
        entry
    }

    fn page_track(entry: u64) -> Track {
        Track {
            accessed: entry & ACCESSED != 0,
            dirty: entry & DIRTY_BY_HARDWARE != 0 && entry & AP_READ_ONLY == 0,
        }
    }

    fn page_phys(entry: u64) -> u64 {
        entry & ADDRESS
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
    /// The bootloader's, enabled by its overlay: see `hermes::dfu::bootloader`.
    #[cfg(CONFIG_DT_HAS_HERMES_MCUBOOT_LOAD_ENABLED)]
    const EXTRA_RAM: &'static [(usize, usize)] = &[(
        hermes_dt::labels::mcuboot_load::REG_ADDR,
        hermes_dt::labels::mcuboot_load::REG_SIZE,
    )];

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

    /// Everything but what a page allows and what's noted of its use, which the architecture lets
    /// change under a TLB that has the old entry: it's a change of address or of memory's kind that
    /// could leave two entries for one address that disagree.
    #[cfg(CONFIG_MM)]
    const BREAK_TO_CHANGE: u64 = !(AP_EL0 | AP_READ_ONLY | ACCESSED | DIRTY_BY_HARDWARE | PXN | UXN);

    #[cfg(CONFIG_MM)]
    fn tables_written(_phys: u64, _len: usize) {
        // SAFETY: only orders writes.
        unsafe { asm!("dsb ishst", options(nostack)) };
    }

    /// By address, at every level, as a table might have gone. Nothing uses ASIDs. This CPU's TLB
    /// only: with several, the others are the kernel's to tell, by its shootdown, which has each of
    /// them discard all of its own.
    #[cfg(CONFIG_MM)]
    fn invalidate_page(addr: usize) {
        // SAFETY: changes nothing but what the TLB holds.
        unsafe {
            asm!(
                "dsb ishst",
                "tlbi vae1, {}",
                "dsb nsh",
                "isb",
                in(reg) addr >> 12,
                options(nostack),
            )
        };
    }

    /// The same, broadcast to the inner shareable domain, which is every CPU here.
    #[cfg(all(CONFIG_MM, CONFIG_SMP))]
    fn invalidate_page_everywhere(addr: usize) {
        // SAFETY: changes nothing but what TLBs hold.
        unsafe {
            asm!(
                "dsb ishst",
                "tlbi vae1is, {}",
                "dsb ish",
                "isb",
                in(reg) addr >> 12,
                options(nostack),
            )
        };
    }
}

/// Turns on the hardware keeping accessed and dirty bits, as much of that as this CPU can do. That
/// only comes into play for what a window's entries ask, as everything else already says "accessed",
/// and has no `DIRTY_BY_HARDWARE`.
#[cfg(CONFIG_MM)]
fn enable_hardware_tracking() {
    const TCR_HA: u64 = 1 << 39;
    const TCR_HD: u64 = 1 << 40;
    let features: u64;
    // SAFETY: reads an ID register.
    unsafe { asm!("mrs {}, id_aa64mmfr1_el1", out(reg) features, options(nomem, nostack)) };
    let bits = match features & 0xf {
        0 => 0,
        1 => TCR_HA,
        _ => TCR_HA | TCR_HD,
    };
    // SAFETY: as just said, this changes what nothing yet asks for. `set_root` discards anything
    // the TLB could have kept of the old setting.
    unsafe {
        asm!(
            "mrs {tmp}, tcr_el1",
            "orr {tmp}, {tmp}, {bits}",
            "msr tcr_el1, {tmp}",
            "isb",
            tmp = out(reg) _,
            bits = in(reg) bits,
            options(nostack),
        )
    };
}

impl MemProtect for Mmu {
    fn init() {
        #[cfg(CONFIG_MM)]
        enable_hardware_tracking();
        mmu::init::<Self>();
    }

    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        mmu::init_secondary::<Self>();
    }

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
