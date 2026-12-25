//! PCI Express as a class: every function in the hierarchy, wherever it is, and not only on bus 0 at
//! function 0 as `storage::pci` is for the drivers that came first. What's done with what's found is in
//! `hermes_kcore::pcie`, and what's here opens the devicetree's configuration space.
//!
//! The walk that gives bridges bus numbers only happens if the node says `hermes,enumerate`. With no
//! firmware, on `virt`, nothing's reachable beyond bus 0 without it. With SeaBIOS, on `q35`, it's what
//! the firmware left.

use hermes_dt::labels::pcie as node;
use hermes_kcore::device::Device;
use hermes_kcore::pcie::{Bar, Bdf, ConfigSpace, Function, PcieError, Resources, Walked, Window};
use hermes_kcore::regs::Regs;

pub use hermes_kcore::pcie::{BarKind, COMMAND_BUS_MASTER, COMMAND_INTX_DISABLE, COMMAND_IO, COMMAND_MEMORY};

const BASE: usize = node::REG_ADDR;
/// The last bus its configuration space has room for.
const MAX_BUS: u8 = ((node::REG_SIZE >> 20) - 1) as u8;
/// How many it has room for, as a comparison with 255 is no comparison at all.
const BUSES: usize = node::REG_SIZE >> 20;

/// The configuration registers of every function, in memory.
#[derive(Clone, Copy)]
pub struct Ecam;

impl ConfigSpace for Ecam {
    fn read32(&mut self, bdf: Bdf, register: u16) -> u32 {
        if usize::from(bdf.bus) >= BUSES {
            return u32::MAX;
        }
        let address = BASE + bdf.ecam_offset() + usize::from(register);
        // SAFETY: inside the configuration space the devicetree gives, which is device memory, and
        // reading a function that isn't there returns all ones.
        unsafe { (address as *const u32).read_volatile() }
    }

    fn write32(&mut self, bdf: Bdf, register: u16, value: u32) {
        if usize::from(bdf.bus) >= BUSES {
            return;
        }
        let address = BASE + bdf.ecam_offset() + usize::from(register);
        // SAFETY: as in `read32`, and whoever calls this is taking charge of that function.
        unsafe { (address as *mut u32).write_volatile(value) }
    }
}

/// The `nth` function in the hierarchy with this ID, from the top.
pub fn find(vendor: u16, device: u16, nth: usize) -> Option<Function> {
    let mut left = nth;
    let mut found = None;
    hermes_kcore::pcie::visit_tree(&mut Ecam, &mut |function| {
        if found.is_none() && function.vendor == vendor && function.device == device {
            if left == 0 {
                found = Some(function);
            } else {
                left -= 1;
            }
        }
    });
    found
}

/// The `nth` function in the hierarchy of this class, subclass and programming interface, from the top: for
/// what's the same whoever made it.
pub fn find_class(class: u32, nth: usize) -> Option<Function> {
    let mut left = nth;
    let mut found = None;
    hermes_kcore::pcie::visit_tree(&mut Ecam, &mut |function| {
        if found.is_none() && function.class == class {
            if left == 0 {
                found = Some(function);
            } else {
                left -= 1;
            }
        }
    });
    found
}

/// Calls `visit` for each function that's reachable, and changes nothing.
pub fn for_each(mut visit: impl FnMut(Function)) {
    hermes_kcore::pcie::visit_tree(&mut Ecam, &mut visit);
}

/// One of a function's regions, by the number of its first register: `None` if it hasn't got one.
pub fn bar(bdf: Bdf, index: u8) -> Result<Option<Bar>, PcieError> {
    hermes_kcore::pcie::read_bar(&mut Ecam, bdf, index).map(|(bar, _)| bar)
}

pub fn capability(bdf: Bdf, id: u8) -> Option<u16> {
    hermes_kcore::pcie::capability(&mut Ecam, bdf, id)
}

pub fn interrupt_pin(bdf: Bdf) -> u8 {
    hermes_kcore::pcie::interrupt_pin(&mut Ecam, bdf)
}

/// Places a memory region at `address`, aligned to its size. Decoding is left as it was.
pub fn place_bar(bdf: Bdf, index: u8, address: u64) -> Result<Bar, PcieError> {
    hermes_kcore::pcie::place_bar(&mut Ecam, bdf, index, address)
}

/// Where the function's MSI-X table is, if it has one.
pub fn msix_table(bdf: Bdf) -> Option<hermes_kcore::pcie::MsixTable> {
    hermes_kcore::pcie::msix_table(&mut Ecam, bdf)
}

/// Interrupts by MSI, to `address` with `data`, with MSI-X and INTx off.
pub fn enable_msi(bdf: Bdf, address: u64, data: u16) -> Result<(), PcieError> {
    hermes_kcore::pcie::enable_msi(&mut Ecam, bdf, address, data)
}

/// Interrupts by MSI-X, with MSI and INTx off. The table's entries are the caller's to fill.
pub fn enable_msix(bdf: Bdf) -> Result<hermes_kcore::pcie::MsixTable, PcieError> {
    hermes_kcore::pcie::enable_msix(&mut Ecam, bdf)
}

/// Interrupts by INTx, with MSI and MSI-X off.
pub fn enable_intx(bdf: Bdf) {
    hermes_kcore::pcie::enable_intx(&mut Ecam, bdf)
}

/// Turns on these command bits, leaving the status and any others alone.
pub fn enable(bdf: Bdf, command: u16) {
    const COMMAND: u16 = 0x04;
    // Status is the top half, whose error bits clear by being written with ones: none are written.
    let now = Ecam.read32(bdf, COMMAND) & 0xffff;
    Ecam.write32(bdf, COMMAND, now | u32::from(command));
}

/// Places a region in I/O space, and lets the function answer there.
pub fn place_io(bdf: Bdf, index: u8, port: u16) {
    Ecam.write32(bdf, 0x10 + 4 * u16::from(index), u32::from(port) | 1);
    enable(bdf, COMMAND_IO);
}

/// Registers that are bytes in PCI's I/O space, which is ports on a PC, and a window of memory elsewhere.
#[derive(Clone, Copy)]
pub struct IoRegs(pub u16);

impl Regs for IoRegs {
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    fn read(&mut self, offset: usize) -> u32 {
        u32::from(crate::shared::port::read8(self.0 + offset as u16))
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    fn write(&mut self, offset: usize, value: u32) {
        crate::shared::port::write8(self.0 + offset as u16, value as u8);
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
    fn read(&mut self, offset: usize) -> u32 {
        let address = node::IO_MMIO as usize + usize::from(self.0) + offset;
        // SAFETY: the window the devicetree says I/O space is in.
        u32::from(unsafe { (address as *const u8).read_volatile() })
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
    fn write(&mut self, offset: usize, value: u32) {
        let address = node::IO_MMIO as usize + usize::from(self.0) + offset;
        // SAFETY: as in `read`.
        unsafe { (address as *mut u8).write_volatile(value as u8) }
    }
}

impl IoRegs {
    /// The registers of some cards are only ever whole words.
    pub fn write32(&self, offset: usize, value: u32) {
        #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
        crate::shared::port::write32(self.0 + offset as u16, value);
        #[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
        // SAFETY: as in `read`.
        unsafe {
            ((node::IO_MMIO as usize + usize::from(self.0) + offset) as *mut u32).write_volatile(value)
        }
    }

    pub fn read32(&self, offset: usize) -> u32 {
        #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
        return crate::shared::port::read32(self.0 + offset as u16);
        #[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
        // SAFETY: as in `read`.
        unsafe {
            ((node::IO_MMIO as usize + usize::from(self.0) + offset) as *const u32).read_volatile()
        }
    }
}

/// What the walk at boot found, if there was one.
static WALKED: crate::bus::IrqCell<Option<Walked>> = crate::bus::IrqCell::new(None);

pub fn walked() -> Option<Walked> {
    WALKED.with(|walked| *walked)
}

fn init(_device: &'static Device) -> Result<(), i32> {
    if node::HERMES_ENUMERATE {
        let resources = Resources {
            memory: Window::new(u64::from(node::MEMORY_WINDOW), u64::from(node::MEMORY_WINDOW_SIZE)),
            io: Window::new(u64::from(node::IO_WINDOW), u64::from(node::IO_WINDOW_SIZE)),
        };
        let (walked, _) = hermes_kcore::pcie::enumerate(&mut Ecam, resources, MAX_BUS, &mut |_, _| {});
        WALKED.with(|slot| *slot = Some(walked));
    }
    Ok(())
}

// Before everything else, as other drivers place what they use for themselves, after this if it happens.
hermes_kcore::device_define!(
    pub DEVICE,
    node = hermes_dt::labels::pcie,
    level = Early,
    init = init,
);
