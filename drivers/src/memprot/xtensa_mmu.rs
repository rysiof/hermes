//! Xtensa's MMU, version 3, as on the dc233c: Zephyr's two levels of `kcore::xtensa_mmu`, refilled
//! into the TLB by the hardware through the PTEVADDR window, with the L1 table in DTLB way 7, and the
//! misses it can't refill resolved by the port's vectors. The kernel is ring 0 and a domain's pages ring
//! 3, whose ASID is the domain's. Reset leaves way 6 as the identity for the kernel, so turning the MMU
//! on is `init` taking that away, once the kernel's map is in place. See §7.59 of the design.

// An entry isn't in memory as `kcore::pagetable` hands it over, and with several CPUs a window's entries
// are written in one step, just as they're handed over: see `mmu::window`. Nothing builds that today.
#[cfg(all(CONFIG_MM, CONFIG_SMP))]
compile_error!("hermes::mm with several CPUs needs Xtensa's entries swapped in the form memory holds");

use super::mmu::{self, MmuHardware};
use super::{MemError, MemProtect, Region};
use hermes_arch::mmu as cpu;
use hermes_dt::chosen::sram;
use hermes_kcore::xtensa_mmu::XtensaMmu;

pub struct Mmu;

/// The ASIDs of rings 0 to 2: ring 0's has to be 1. Only ring 3's changes.
const RINGS_0_TO_2: u32 = 0x0003_0201;
/// Ring 3's with no domain active, and then each domain's, from the next.
const NO_DOMAIN_ASID: u32 = 4;
const _: () = assert!(NO_DOMAIN_ASID as usize + 1 + MAX_DOMAINS <= 255, "an ASID is 8 bits");
#[cfg(CONFIG_USERSPACE)]
const MAX_DOMAINS: usize = hermes_config::MAX_DOMAINS as usize;
#[cfg(not(CONFIG_USERSPACE))]
const MAX_DOMAINS: usize = 0;

fn rasid(ring3: u32) -> u32 {
    ring3 << 24 | RINGS_0_TO_2
}

fn domain_asid(domain: u16) -> u32 {
    NO_DOMAIN_ASID + 1 + domain as u32
}

impl MmuHardware for Mmu {
    type Format = XtensaMmu;

    /// `sim` has no devices: its console is `simcall`.
    const DEVICES: &'static [(usize, usize)] = &[];
    const RAM: (usize, usize) = (sram::REG_ADDR, sram::REG_SIZE);
    /// See [`Self::invalidate_page`]. There's no port to several of these CPUs, so nobody asks yet.
    #[cfg(CONFIG_MM)]
    const REMEMBERS_ABSENT: bool = true;

    /// The L1 table in way 7, and the auto-refill ways emptied, as what's there may be from the last
    /// map, including the pages of its L2 tables.
    fn set_root(root: u64) {
        cpu::set_l1(root as u32);
    }

    /// An entry with nothing in it is cached as well, as no access, so this is needed after a new one
    /// as much as after a change.
    #[cfg(CONFIG_MM)]
    fn invalidate_page(addr: usize) {
        cpu::invalidate(addr);
    }

    /// A page of L2 tables is cached as any other page, at its place in the window.
    #[cfg(CONFIG_MM)]
    fn invalidate_walks(_addr: usize) {
        cpu::flush();
    }

    #[cfg(CONFIG_MM)]
    fn tables_changed() {
        cpu::flush();
    }
}

impl MemProtect for Mmu {
    /// The window and the vectors' alias first, then the kernel's map, then the identity map of
    /// reset gone.
    fn init() {
        cpu::set_rasid(rasid(NO_DOMAIN_ASID));
        cpu::prepare();
        mmu::init::<Self>();
        cpu::finish();
    }

    fn update_domain(domain: u16, regions: &[Region]) -> Result<(), MemError> {
        mmu::update_domain::<Self>(domain, regions)
    }

    fn destroy_domain(domain: u16) {
        mmu::destroy_domain::<Self>(domain);
    }

    /// The domain's ASID for ring 3, then its map, which flushes what the last one left.
    fn activate(domain: u16, _regions: &[Region]) {
        cpu::set_rasid(rasid(domain_asid(domain)));
        mmu::activate::<Self>(domain);
    }

    fn deactivate() {
        cpu::set_rasid(rasid(NO_DOMAIN_ASID));
        mmu::deactivate::<Self>();
    }

    fn set_kernel_executable(start: usize, size: usize, executable: bool) -> Result<(), MemError> {
        mmu::set_kernel_executable::<Self>(start, size, executable)
    }
}
