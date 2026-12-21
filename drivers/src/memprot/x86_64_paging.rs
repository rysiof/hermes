//! x86_64 paging: four levels of 4 KiB tables. The boot code's map of the low 4 GiB, all of
//! it writable and executable by the kernel, only has to last until this replaces it.

use super::mmu::{self, MmuHardware};
use super::{MemError, MemProtect, Region};
use core::arch::asm;
use hermes_dt::chosen::sram;
use hermes_dt::labels::{ioapic, lapic, pcie, sdhci, virtio_pci};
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
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;
const LAST_LEVEL: usize = 3;

const CR0_WRITE_PROTECT: u64 = 1 << 16;
const MSR_EFER: u32 = 0xc000_0080;
const EFER_NO_EXECUTE: u32 = 1 << 11;

pub struct Paging4;

impl Format for Paging4 {
    const LEVELS: usize = 4;
    const FIRST_BLOCK_LEVEL: usize = 2;

    /// Each level's permissions are combined with the last's, so all of them is the job of
    /// the leaf, and tables allow everything.
    fn table_entry(phys: u64) -> u64 {
        phys | PRESENT | WRITABLE | USER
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
        level < LAST_LEVEL && entry & PRESENT != 0 && entry & HUGE == 0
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

/// RAM ends where the devicetree says, and starts at address zero: the low megabyte has
/// nothing the kernel uses, but sits in one 2 MiB block with the start of the image.
const RAM_START: usize = sram::REG_ADDR;

pub struct Paging;

impl MmuHardware for Paging {
    type Format = Paging4;

    /// The I/O APIC and local APIC, and PCI's registers and memory window.
    const DEVICES: &'static [(usize, usize)] = &[
        (
            ioapic::REG_ADDR & !(MIB2 - 1),
            (lapic::REG_ADDR + lapic::REG_SIZE).next_multiple_of(MIB2) - (ioapic::REG_ADDR & !(MIB2 - 1)),
        ),
        (pcie::REG_ADDR, pcie::REG_SIZE),
        (sdhci::BAR_ADDRESS as usize, MIB2),
        (virtio_pci::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_DMA_EDU)]
        (hermes_dt::labels::dma_edu::BAR_ADDRESS as usize, MIB2),
        // bochs-display's registers, and as much of its video memory as the screen uses.
        #[cfg(CONFIG_DISPLAY_BOCHS)]
        (hermes_dt::labels::display_bochs::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_DISPLAY_BOCHS)]
        (
            hermes_dt::labels::display_bochs::FRAMEBUFFER_ADDRESS as usize,
            (hermes_dt::labels::display_bochs::WIDTH as usize
                * hermes_dt::labels::display_bochs::HEIGHT as usize
                * hermes_dt::labels::display_bochs::BITS_PER_PIXEL as usize
                / 8)
            .next_multiple_of(MIB2),
        ),
        #[cfg(CONFIG_UHC_XHCI)]
        (hermes_dt::labels::usb0::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_ETH_E1000)]
        (hermes_dt::labels::e1000_0::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_ETH_E1000E)]
        (hermes_dt::labels::e1000e0::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_ETH_IGB)]
        (hermes_dt::labels::igb0::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_NVME)]
        (hermes_dt::labels::nvme0::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_AHCI)]
        (hermes_dt::labels::ahci0::BAR_ADDRESS as usize, MIB2),
        #[cfg(CONFIG_PCIE)]
        (pcie::MEMORY_WINDOW as usize, pcie::MEMORY_WINDOW_SIZE as usize),
    ];
    const RAM: (usize, usize) = (RAM_START, sram::REG_SIZE);

    fn set_root(root: u64) {
        // SAFETY: every root the kernel makes maps the kernel at the same addresses, so this
        // code keeps running through the switch. Writing CR3 discards what was cached.
        unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack)) };
    }

    /// `invlpg` takes out what the paging-structure caches have for this address as well.
    #[cfg(CONFIG_MM)]
    fn invalidate_page(addr: usize) {
        // SAFETY: changes nothing but what the TLB holds.
        unsafe { asm!("invlpg [{}]", in(reg) addr, options(nostack)) };
    }
}

/// Makes the page tables' NX and read-only bits count, for this CPU. The boot map sets none of them, so
/// nothing changes until the new map goes in.
fn enable_protection_bits() {
    // SAFETY: as above.
    unsafe {
        asm!(
            "rdmsr",
            "or eax, {nx:e}",
            "wrmsr",
            "mov {tmp}, cr0",
            "or {tmp}, {wp}",
            "mov cr0, {tmp}",
            nx = in(reg) EFER_NO_EXECUTE,
            wp = in(reg) CR0_WRITE_PROTECT,
            tmp = out(reg) _,
            in("ecx") MSR_EFER,
            out("eax") _,
            out("edx") _,
            options(nostack),
        )
    };
}

impl MemProtect for Paging {
    fn init() {
        enable_protection_bits();
        mmu::init::<Self>();
    }

    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        enable_protection_bits();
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
