//! An NVMe controller on PCI, as QEMU's `nvme`, after Zephyr's `drivers/disk/nvme`. What the controller is
//! told is `hermes_kcore::storage::nvme`'s; this finds the function, places its first region where the
//! devicetree says, lets it reach memory, and routes its vector 0: by MSI-X on x86, where it can be sent to
//! the local APIC, by INTx elsewhere, or nowhere, as the node's `interrupt-mode` says.

use crate::bus::Mmio;
use crate::ethernet::dma::{DmaBlock, Memory};
use crate::pcie;
use hermes_kcore::regs::Regs;
use hermes_kcore::storage::StorageError;
use hermes_kcore::storage::nvme::{MEMORY, Nvme};

/// QEMU's, as Red Hat's ID.
const VENDOR: u16 = 0x1b36;
const DEVICE: u16 = 0x0010;
/// The most the devicetree's window for it has room for.
const WINDOW: u64 = 0x20_0000;
const BAR_REGISTERS: u8 = 0;

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
mod message {
    /// The local APIC's address for messages, with the destination's ID in bits 12 and up.
    pub const ADDRESS: u64 = 0xfee0_0000;
    /// A line's vector, as the local APIC's interrupt controller numbers them.
    pub const FIRST_VECTOR: u32 = 32;
}

/// How its completions are noticed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    MsiX,
    Intx,
    /// Not at all, so looked for.
    None,
}

pub const fn mode_of(name: &str) -> Mode {
    match name.as_bytes() {
        // A message needs something to send it to, and only x86's local APIC is that here.
        b"msix" if cfg!(any(target_arch = "x86_64", target_arch = "x86")) => Mode::MsiX,
        b"none" => Mode::None,
        _ => Mode::Intx,
    }
}

pub type Controller = Nvme<Mmio, Memory>;

/// A controller found and given its resources, not yet started.
pub struct Found {
    pub controller: Controller,
    /// Its registers again, for an interrupt handler, which can't wait for the controller.
    pub mmio: Mmio,
    /// The line, with its priority.
    pub interrupt: (u32, u8),
    pub mode: Mode,
    /// The controller's memory again, for an interrupt handler to look in, and only look.
    pub memory: Memory,
    /// Its MSI-X entry, masked until [`Found::unmask`].
    msix_entry: Option<usize>,
}

/// Bit 0 of an MSI-X entry's vector control: masked.
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
const MSIX_MASKED: u32 = 1;

impl Found {
    /// Lets its MSI-X entry send, once its handler's connected.
    pub fn unmask(&self) {
        if let Some(entry) = self.msix_entry {
            Mmio(entry).write(12, 0);
        }
    }
}

fn take(
    block: &'static DmaBlock<MEMORY>,
    instance: usize,
    bar_address: usize,
    interrupt: (u32, u8),
    mode: Mode,
) -> Result<Found, StorageError> {
    let function = pcie::find(VENDOR, DEVICE, instance).ok_or(StorageError::NoDevice)?;
    let bdf = function.bdf;
    let bar = pcie::place_bar(bdf, BAR_REGISTERS, bar_address as u64).map_err(|_| StorageError::Unsupported)?;
    if bar.size > WINDOW {
        return Err(StorageError::Unsupported);
    }
    pcie::enable(bdf, pcie::COMMAND_MEMORY | pcie::COMMAND_BUS_MASTER);
    let (mode, msix_entry) = route(bdf, bar_address, interrupt.0, mode)?;
    let memory = block.take().ok_or(StorageError::Busy)?;
    let alias = memory.alias();
    let mmio = Mmio(bar_address);
    Ok(Found {
        controller: Nvme::new(mmio, memory, hermes_config::NVME_IO_ENTRIES as usize)?,
        mmio,
        interrupt,
        mode,
        memory: alias,
        msix_entry,
    })
}

/// Sends vector 0 where the mode says, as far as it can. An MSI-X entry is written masked, for
/// [`Found::unmask`] once there's a handler.
fn route(
    bdf: hermes_kcore::pcie::Bdf,
    bar_address: usize,
    line: u32,
    mode: Mode,
) -> Result<(Mode, Option<usize>), StorageError> {
    let _ = (bar_address, line);
    match mode {
        #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
        Mode::MsiX => {
            let table = pcie::msix_table(bdf).ok_or(StorageError::Unsupported)?;
            // QEMU's table is in the region with the registers, which is the only one placed.
            if table.bar != BAR_REGISTERS {
                return Err(StorageError::Unsupported);
            }
            let address = message::ADDRESS | u64::from(crate::timer::lapic::id()) << 12;
            let at = bar_address + table.offset as usize;
            let mut entry = Mmio(at);
            let mut words = hermes_kcore::pcie::msix_entry(address, line + message::FIRST_VECTOR);
            words[3] |= MSIX_MASKED;
            for (index, word) in words.iter().enumerate() {
                entry.write(4 * index, *word);
            }
            pcie::enable_msix(bdf).map_err(|_| StorageError::Unsupported)?;
            Ok((Mode::MsiX, Some(at)))
        }
        Mode::None => {
            pcie::enable_intx(bdf);
            pcie::enable(bdf, pcie::COMMAND_INTX_DISABLE);
            Ok((Mode::None, None))
        }
        _ => {
            pcie::enable_intx(bdf);
            Ok((Mode::Intx, None))
        }
    }
}

macro_rules! define_nvme {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            static BLOCK: DmaBlock<MEMORY> = DmaBlock::new();

            /// The controller, the first time it's asked for.
            pub fn open() -> Result<Found, StorageError> {
                take(
                    &BLOCK,
                    node::INSTANCE as usize,
                    node::BAR_ADDRESS as usize,
                    (node::IRQ, node::IRQ_PRIORITY),
                    mode_of(node::INTERRUPT_MODE),
                )
            }
        }
    };
}

hermes_dt::dt_foreach_okay_nvme_controller!(define_nvme);

/// The devicetree's first controller, the first time it's asked for.
pub fn open() -> Result<Found, StorageError> {
    let mut found = Err(StorageError::NoDevice);
    let mut first = true;
    macro_rules! try_node {
        ($node:ident) => {
            if first {
                first = false;
                found = $node::open();
            }
        };
    }
    hermes_dt::dt_foreach_okay_nvme_controller!(try_node);
    let _ = first;
    found
}
