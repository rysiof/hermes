//! 32-bit x86 paging, by PAE: three levels, a root of four entries of 1 GiB each, then 2 MiB and 4 KiB.
//! PAE's entries are 64-bit, as long mode's are, which is what has room for NX. The CPU starts with
//! paging off, so turning it on is part of `init`, on the identity map the kernel's own map is.

use super::mmu::{self, MmuHardware};
use super::{MemError, MemProtect, Region};
use core::arch::asm;
use hermes_dt::chosen::sram;
use hermes_dt::labels::{ioapic, lapic};
use hermes_kcore::pagetable::{Attr, Format, Track, shift_of};

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
const HUGE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;
/// What PAE's physical addresses can be, 52 bits of them, though this has no use for more than 32.
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;
const LAST_LEVEL: usize = 2;

const CR0_PAGING: u32 = 1 << 31;
const CR0_WRITE_PROTECT: u32 = 1 << 16;
const CR4_PAE: u32 = 1 << 5;
const MSR_EFER: u32 = 0xc000_0080;
const EFER_NO_EXECUTE: u32 = 1 << 11;

pub struct Pae;

impl Format for Pae {
    const LEVELS: usize = 3;
    /// 2 MiB blocks. A root entry can't be one.
    const FIRST_BLOCK_LEVEL: usize = 1;

    /// Each level's permissions are combined with the last's, so all of them is the job of
    /// the leaf, and tables allow everything.
    fn table_entry(phys: u64) -> u64 {
        phys | PRESENT | WRITABLE | USER
    }

    /// The root's entries are read into the CPU when CR3 is written, and have no permissions: the
    /// bits that would be are reserved there, and set, they make writing CR3 fault.
    fn table_entry_at(phys: u64, level: usize) -> u64 {
        if level == 0 {
            phys | PRESENT
        } else {
            Self::table_entry(phys)
        }
    }

    fn leaf_entry(phys: u64, level: usize, attr: Attr) -> u64 {
        let size = if level == LAST_LEVEL { 0 } else { HUGE };
        let bits = match attr {
            Attr::KernelCode => 0,
            Attr::KernelReadOnly => NO_EXECUTE,
            Attr::KernelData => WRITABLE | NO_EXECUTE,
            Attr::KernelDevice => WRITABLE | NO_EXECUTE | WRITE_THROUGH | CACHE_DISABLE,
            Attr::UserCode => USER,
            Attr::UserReadOnly => USER | NO_EXECUTE,
            Attr::UserData => USER | WRITABLE | NO_EXECUTE,
        };
        phys | PRESENT | size | bits
    }

    fn is_table(entry: u64, level: usize) -> bool {
        level < LAST_LEVEL && entry & PRESENT != 0 && (level == 0 || entry & HUGE == 0)
    }

    fn is_present(entry: u64) -> bool {
        entry & PRESENT != 0
    }

    fn table_phys(entry: u64) -> u64 {
        entry & ADDRESS
    }

    fn split_entry(entry: u64, level: usize, index: usize) -> u64 {
        let child = level + 1;
        let size = 1u64 << shift_of(Self::LEVELS, child);
        let kind = if child == LAST_LEVEL { 0 } else { HUGE };
        ((entry & !ADDRESS & !HUGE) + (entry & ADDRESS) + index as u64 * size) | kind
    }

    fn decode_leaf(entry: u64, _level: usize) -> (u64, Attr) {
        let attr = match (entry & USER != 0, entry & WRITABLE != 0, entry & NO_EXECUTE != 0) {
            (true, false, false) => Attr::UserCode,
            (true, false, true) => Attr::UserReadOnly,
            (true, true, _) => Attr::UserData,
            (false, false, false) => Attr::KernelCode,
            (false, false, true) => Attr::KernelReadOnly,
            (false, true, _) if entry & CACHE_DISABLE != 0 => Attr::KernelDevice,
            (false, true, _) => Attr::KernelData,
        };
        (entry & ADDRESS, attr)
    }

    /// The hardware keeps these up to date by itself.
    fn page_entry(phys: u64, attr: Attr, track: Track) -> u64 {
        let accessed = if track.accessed { ACCESSED } else { 0 };
        let dirty = if track.dirty { DIRTY } else { 0 };
        Self::leaf_entry(phys, LAST_LEVEL, attr) | accessed | dirty
    }

    fn page_track(entry: u64) -> Track {
        Track {
            accessed: entry & ACCESSED != 0,
            dirty: entry & DIRTY != 0,
        }
    }

    fn page_phys(entry: u64) -> u64 {
        entry & ADDRESS
    }
}

const MIB2: usize = 2 * 1024 * 1024;

pub struct Paging;

/// Writes CR3, which also reads the root's four entries into the CPU, and discards what the TLB has.
fn load_root(root: u32) {
    // SAFETY: every root the kernel makes maps the kernel at the same addresses, so this code keeps
    // running through the switch.
    unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack)) };
}

impl MmuHardware for Paging {
    type Format = Pae;

    /// The I/O APIC and local APIC, in the 2 MiB blocks around them.
    const DEVICES: &'static [(usize, usize)] = &[
        (
            ioapic::REG_ADDR & !(MIB2 - 1),
            (lapic::REG_ADDR + lapic::REG_SIZE).next_multiple_of(MIB2) - (ioapic::REG_ADDR & !(MIB2 - 1)),
        ),
        // PCI's configuration space, and the regions of what's on it that a driver places.
        #[cfg(CONFIG_PCI_ECAM)]
        (hermes_dt::labels::pcie::REG_ADDR, hermes_dt::labels::pcie::REG_SIZE),
        #[cfg(CONFIG_ETH_E1000)]
        (hermes_dt::labels::e1000_0::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_ETH_E1000E)]
        (hermes_dt::labels::e1000e0::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_ETH_IGB)]
        (hermes_dt::labels::igb0::BAR_ADDRESS as usize, MIB2),
    ];
    const RAM: (usize, usize) = (sram::REG_ADDR, sram::REG_SIZE);

    fn set_root(root: u64) {
        load_root(root as u32);
        // A double fault switches tasks, and the task it goes to loads its own CR3: one that maps the
        // kernel, as this one does.
        hermes_arch::set_fault_root(root as u32);
    }

    /// `invlpg` takes out what the paging-structure caches have for this address as well.
    #[cfg(CONFIG_MM)]
    fn invalidate_page(addr: usize) {
        // SAFETY: changes nothing but what the TLB holds.
        unsafe { asm!("invlpg [{}]", in(reg) addr, options(nostack)) };
    }

    /// A domain's window was given a root entry, which the CPU only reads with CR3. That root may be
    /// the one in use, and the CPU must see it before anything there is touched.
    #[cfg(CONFIG_MM)]
    fn tables_changed() {
        let root: u32;
        // SAFETY: only reads CR3, to write it back.
        unsafe { asm!("mov {}, cr3", out(reg) root, options(nomem, nostack)) };
        load_root(root);
    }
}

impl MemProtect for Paging {
    /// PAE and NX first, then the map, then paging on, and the kernel's read-only pages read-only to
    /// it as well, by WP.
    fn init() {
        // SAFETY: none of this changes anything until paging is on, and then the map is the identity.
        unsafe {
            asm!(
                "mov {tmp}, cr4",
                "or {tmp}, {pae}",
                "mov cr4, {tmp}",
                "rdmsr",
                "or eax, {nx}",
                "wrmsr",
                pae = in(reg) CR4_PAE,
                nx = in(reg) EFER_NO_EXECUTE,
                tmp = out(reg) _,
                in("ecx") MSR_EFER,
                out("eax") _,
                out("edx") _,
                options(nostack),
            );
        }
        mmu::init::<Self>();
        // SAFETY: CR3 holds the kernel's map, which is the identity for all the kernel uses.
        unsafe {
            asm!(
                "mov {tmp}, cr0",
                "or {tmp}, {bits}",
                "mov cr0, {tmp}",
                "jmp 2f",
                "2:",
                bits = in(reg) CR0_PAGING | CR0_WRITE_PROTECT,
                tmp = out(reg) _,
                options(nostack),
            );
        }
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
