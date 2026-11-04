//! An xHCI controller on bus 0 of PCI: QEMU's `qemu-xhci` or `nec-usb-xhci`. Its registers go where the
//! devicetree says, it's let reach memory, and its interrupter 0 interrupts by MSI on x86, where it can be
//! sent to the local APIC, and by INTx elsewhere, which the devicetree routes by slot.

use crate::storage::pci;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use hermes_kcore::regs::Regs;
use hermes_kcore::usb::UsbError;
use hermes_kcore::usb::xhci::{InterruptRegisters, MEMORY, Xhci};
use hermes_kcore::virtio::SharedMemory;

/// QEMU's own, as Red Hat's, and NEC's uPD720200, which QEMU also models.
const IDS: [(u16, u16, &str); 2] = [(0x1b36, 0x000d, "qemu-xhci"), (0x1033, 0x0194, "nec-usb-xhci")];
/// The most the devicetree's window for it has room for.
const WINDOW: u64 = 0x10_0000;

const STATUS_REGISTER: usize = 0x04;
const STATUS_HAS_CAPABILITIES: u32 = 1 << (16 + 4);
const CAPABILITIES_POINTER: usize = 0x34;
#[cfg(target_arch = "x86_64")]
const CAPABILITY_MSI: u8 = 0x05;
const CAPABILITY_MSIX: u8 = 0x11;
const MSIX_ENABLE: u16 = 1 << 15;
#[cfg(target_arch = "x86_64")]
const MSIX_FUNCTION_MASK: u16 = 1 << 14;
#[cfg(target_arch = "x86_64")]
const FIRST_VECTOR: u32 = 32;
#[cfg(target_arch = "x86_64")]
const MSI_ADDRESS: u32 = 0xfee0_0000;
#[cfg(target_arch = "x86_64")]
const MSI_ENABLE: u16 = 1;
const COMMAND_REGISTER: usize = 0x04;
const COMMAND_INTX_DISABLE: u16 = 1 << 10;

/// The controller's registers, in memory.
#[derive(Clone, Copy)]
pub struct Mmio {
    base: usize,
}

impl Regs for Mmio {
    fn read(&mut self, offset: usize) -> u32 {
        // SAFETY: inside the region PCI placed at `base`, whose size was checked to hold the controller's
        // registers, in device memory.
        unsafe { ((self.base + offset) as *const u32).read_volatile() }
    }

    fn write(&mut self, offset: usize, value: u32) {
        // SAFETY: as in `read`.
        unsafe { ((self.base + offset) as *mut u32).write_volatile(value) }
    }
}

/// Orders everything the controller can see, in memory and registers, against everything after it.
fn barrier() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: changes nothing but the order of memory accesses.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags))
    };
    #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
    // SAFETY: as above.
    unsafe {
        asm!("fence iorw, iorw", options(nostack, preserves_flags))
    };
    #[cfg(target_arch = "x86_64")]
    // SAFETY: as above.
    unsafe {
        asm!("mfence", options(nostack, preserves_flags))
    };
}

unsafe extern "Rust" {
    /// Puts what's been written where a device can see it.
    safe fn hermes_dma_clean(address: usize, size: usize);
    /// Has the next read of this come from where a device can have written it.
    safe fn hermes_dma_forget(address: usize, size: usize);
}

/// The memory the controller shares, aligned so that nothing in it crosses 64 KiB, as a TRB's buffer
/// mustn't. A static is RAM at its physical address on every board this runs on.
#[repr(C, align(65536))]
pub struct DmaBlock(UnsafeCell<[u8; MEMORY]>);

// SAFETY: only reached through the one `Memory` that `take` makes.
unsafe impl Sync for DmaBlock {}

impl DmaBlock {
    pub const fn new() -> Self {
        Self(UnsafeCell::new([0; MEMORY]))
    }
}

impl Default for DmaBlock {
    fn default() -> Self {
        Self::new()
    }
}

/// The block in use. Holds an address, as the controller writes to it too.
pub struct Memory {
    base: usize,
}

impl Memory {
    fn at(&self, offset: usize, length: usize) -> usize {
        assert!(offset + length <= MEMORY, "{offset:#x} outside the controller's memory");
        self.base + offset
    }
}

impl SharedMemory for Memory {
    fn base(&self) -> u64 {
        self.base as u64
    }

    fn size(&self) -> usize {
        MEMORY
    }

    fn load16(&self, offset: usize) -> u16 {
        hermes_dma_forget(self.at(offset, 2), 2);
        // SAFETY: inside the block, which `at` checks, and written behind the compiler's back by the
        // controller, hence volatile. Everything's laid out aligned to at least its width.
        unsafe { (self.at(offset, 2) as *const u16).read_volatile() }.to_le()
    }

    fn load32(&self, offset: usize) -> u32 {
        hermes_dma_forget(self.at(offset, 4), 4);
        // SAFETY: as in `load16`.
        unsafe { (self.at(offset, 4) as *const u32).read_volatile() }.to_le()
    }

    fn store16(&mut self, offset: usize, value: u16) {
        // SAFETY: as in `load16`.
        unsafe { (self.at(offset, 2) as *mut u16).write_volatile(value.to_le()) }
        hermes_dma_clean(self.at(offset, 2), 2);
    }

    fn store32(&mut self, offset: usize, value: u32) {
        // SAFETY: as in `load16`.
        unsafe { (self.at(offset, 4) as *mut u32).write_volatile(value.to_le()) }
        hermes_dma_clean(self.at(offset, 4), 4);
    }

    fn read(&self, offset: usize, out: &mut [u8]) {
        hermes_dma_forget(self.at(offset, out.len()), out.len());
        // SAFETY: inside the block, and not `out`. A buffer's the controller's only between its TD's
        // doorbell and its event, which keep this copy on the right side.
        unsafe { core::ptr::copy_nonoverlapping(self.at(offset, out.len()) as *const u8, out.as_mut_ptr(), out.len()) }
    }

    fn write(&mut self, offset: usize, data: &[u8]) {
        // SAFETY: as in `read`.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.at(offset, data.len()) as *mut u8, data.len()) }
        hermes_dma_clean(self.at(offset, data.len()), data.len());
    }

    fn barrier(&self) {
        barrier();
    }
}

pub type Controller = Xhci<Mmio, Memory>;

/// A controller found and given its resources, not yet started.
pub struct Found {
    pub controller: Controller,
    /// Its registers again, for an interrupt handler, which can't wait for the controller.
    pub mmio: Mmio,
    pub interrupt_registers: InterruptRegisters,
    /// The line, with its priority.
    pub interrupt: (u32, u8),
    pub name: &'static str,
    /// Whether its interrupt is a message, which is never shared, and which a controller sends having
    /// already cleared the pending bit it would otherwise be told apart by.
    pub message: bool,
}

/// Walks a function's capabilities for one. It's the device's word, so this stops at the most there could be.
fn capability(device: &pci::Device, id: u8) -> Option<usize> {
    if device.config_read32(STATUS_REGISTER) & STATUS_HAS_CAPABILITIES == 0 {
        return None;
    }
    let mut at = (device.config_read32(CAPABILITIES_POINTER) & 0xfc) as usize;
    for _ in 0..48 {
        if at == 0 {
            return None;
        }
        let word = device.config_read32(at);
        if word as u8 == id {
            return Some(at);
        }
        at = (word >> 8 & 0xfc) as usize;
    }
    None
}

/// Sends its interrupt as a message to this CPU's local APIC, at the vector for `line`: by MSI if it has it,
/// as `nec-usb-xhci` does, or else by entry 0 of its MSI-X table, which is all `qemu-xhci` has.
#[cfg(target_arch = "x86_64")]
fn route_interrupt(device: &pci::Device, line: u32, bar_address: usize) -> Result<(), UsbError> {
    let destination = crate::timer::lapic::id();
    let vector = line + FIRST_VECTOR;
    if let Some(at) = capability(device, CAPABILITY_MSI) {
        device.config_write32(at + 4, MSI_ADDRESS | destination << 12);
        let control = device.config_read32(at) >> 16;
        // With 64-bit addresses, the data is 4 bytes further on.
        let data = if control & 1 << 7 != 0 {
            device.config_write32(at + 8, 0);
            at + 12
        } else {
            at + 8
        };
        device.config_write16(data, vector as u16);
        device.config_write16(at + 2, MSI_ENABLE);
    } else {
        let at = capability(device, CAPABILITY_MSIX).ok_or(UsbError::Unsupported)?;
        let table = device.config_read32(at + 4);
        // Only the first region is placed, so a table anywhere else can't be reached.
        if table & 7 != 0 {
            return Err(UsbError::Unsupported);
        }
        let mut entry = Mmio {
            base: bar_address + (table & !7) as usize,
        };
        entry.write(0, MSI_ADDRESS | destination << 12);
        entry.write(4, 0);
        entry.write(8, vector);
        entry.write(12, 0);
        let control = (device.config_read32(at) >> 16) as u16;
        device.config_write16(at + 2, control & !MSIX_FUNCTION_MASK | MSIX_ENABLE);
    }
    let command = device.config_read32(COMMAND_REGISTER) as u16;
    device.config_write16(COMMAND_REGISTER, command | COMMAND_INTX_DISABLE);
    Ok(())
}

/// Leaves INTx on, as the machine routes it to the line the devicetree says, with MSI-X off, as when it's
/// on the controller sends nothing else.
#[cfg(not(target_arch = "x86_64"))]
fn route_interrupt(device: &pci::Device, _line: u32, _bar_address: usize) -> Result<(), UsbError> {
    if let Some(at) = capability(device, CAPABILITY_MSIX) {
        let control = (device.config_read32(at) >> 16) as u16;
        device.config_write16(at + 2, control & !MSIX_ENABLE);
    }
    let command = device.config_read32(COMMAND_REGISTER) as u16;
    device.config_write16(COMMAND_REGISTER, command & !COMMAND_INTX_DISABLE);
    Ok(())
}

static TAKEN: AtomicBool = AtomicBool::new(false);

fn take(block: &'static DmaBlock, bar_address: usize, interrupt: (u32, u8)) -> Result<Found, UsbError> {
    let (device, name) = IDS
        .iter()
        .find_map(|(vendor, id, name)| pci::find(*vendor, *id).map(|device| (device, *name)))
        .ok_or(UsbError::Disconnected)?;
    if TAKEN.swap(true, Ordering::Acquire) {
        return Err(UsbError::NoResources);
    }
    let size = device.map_bar(0, bar_address).ok_or(UsbError::Unsupported)?;
    if size > WINDOW {
        return Err(UsbError::Unsupported);
    }
    route_interrupt(&device, interrupt.0, bar_address)?;
    let mut mmio = Mmio { base: bar_address };
    let interrupt_registers = InterruptRegisters::read(&mut mmio);
    let memory = Memory {
        base: block.0.get() as usize,
    };
    Ok(Found {
        controller: Xhci::new(mmio, memory)?,
        mmio,
        interrupt_registers,
        interrupt,
        name,
        message: cfg!(target_arch = "x86_64"),
    })
}

macro_rules! define_xhci {
    ($node:ident) => {
        pub mod $node {
            use super::*;

            static BLOCK: DmaBlock = DmaBlock::new();

            /// The controller, the first time it's asked for.
            pub fn open() -> Result<Found, UsbError> {
                take(
                    &BLOCK,
                    hermes_dt::nodes::$node::BAR_ADDRESS as usize,
                    (
                        hermes_dt::nodes::$node::IRQ,
                        hermes_dt::nodes::$node::IRQ_PRIORITY,
                    ),
                )
            }
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_xhci_pci!(define_xhci);

/// The devicetree's first controller, the first time it's asked for.
pub fn open() -> Result<Found, UsbError> {
    let mut found = Err(UsbError::Disconnected);
    let mut first = true;
    macro_rules! try_node {
        ($node:ident) => {
            if first {
                first = false;
                found = $node::open();
            }
        };
    }
    hermes_dt::dt_foreach_okay_hermes_xhci_pci!(try_node);
    let _ = first;
    found
}
