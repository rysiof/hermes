//! An AHCI controller on PCI, as q35's own at 00:1f.2, the ICH9's. Zephyr has no AHCI driver; what the
//! controller is told is `hermes_kcore::storage::ahci`'s. This finds the function by its class, places its
//! ABAR, the sixth region, where the devicetree says, lets it reach memory, and routes its one interrupt by
//! MSI on x86, where it can be sent to the local APIC, or nowhere, as the node's `interrupt-mode` says. Not
//! by INTx: the handler would have to quiet a level it can't without taking the status a waiting command
//! reads.

use crate::bus::Mmio;
use crate::ethernet::dma::{DmaBlock, Memory};
use crate::pcie;
use hermes_kcore::storage::StorageError;
use hermes_kcore::storage::ahci::{Ahci, MEMORY};

/// Mass storage, Serial ATA, AHCI 1.0: the class every AHCI controller has, whoever made it.
const CLASS: u32 = 0x01_06_01;
/// The most the devicetree's window for it has room for.
const WINDOW: u64 = 0x20_0000;
/// The AHCI base address is the last of the six.
const BAR_ABAR: u8 = 5;

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
mod message {
    /// The local APIC's address for messages, with the destination's ID in bits 12 and up.
    pub const ADDRESS: u64 = 0xfee0_0000;
    /// A line's vector, as the local APIC's interrupt controller numbers them.
    pub const FIRST_VECTOR: u32 = 32;
}

/// How a command's end is noticed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Msi,
    /// Not at all, so looked for.
    None,
}

pub const fn mode_of(name: &str) -> Mode {
    match name.as_bytes() {
        // A message needs something to send it to, and only x86's local APIC is that here.
        b"msi" if cfg!(any(target_arch = "x86_64", target_arch = "x86")) => Mode::Msi,
        _ => Mode::None,
    }
}

pub type Controller = Ahci<Mmio, Memory>;

/// A controller found and given its resources, not yet started.
pub struct Found {
    pub controller: Controller,
    /// The line, with its priority.
    pub interrupt: (u32, u8),
    pub mode: Mode,
}

fn take(
    block: &'static DmaBlock<MEMORY>,
    instance: usize,
    bar_address: usize,
    interrupt: (u32, u8),
    mode: Mode,
) -> Result<Found, StorageError> {
    let function = pcie::find_class(CLASS, instance).ok_or(StorageError::NoDevice)?;
    let bdf = function.bdf;
    let bar = pcie::place_bar(bdf, BAR_ABAR, bar_address as u64).map_err(|_| StorageError::Unsupported)?;
    if bar.size > WINDOW {
        return Err(StorageError::Unsupported);
    }
    pcie::enable(bdf, pcie::COMMAND_MEMORY | pcie::COMMAND_BUS_MASTER);
    let mode = route(bdf, interrupt.0, mode);
    let memory = block.take().ok_or(StorageError::Busy)?;
    Ok(Found {
        controller: Ahci::new(Mmio(bar_address), memory)?,
        interrupt,
        mode,
    })
}

/// Sends its interrupt where the mode says, as far as it can: a controller with no MSI is looked at instead.
fn route(bdf: hermes_kcore::pcie::Bdf, line: u32, mode: Mode) -> Mode {
    let _ = line;
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    if mode == Mode::Msi {
        let address = message::ADDRESS | u64::from(crate::timer::lapic::id()) << 12;
        if pcie::enable_msi(bdf, address, (line + message::FIRST_VECTOR) as u16).is_ok() {
            return Mode::Msi;
        }
    }
    let _ = mode;
    pcie::enable_intx(bdf);
    pcie::enable(bdf, pcie::COMMAND_INTX_DISABLE);
    Mode::None
}

macro_rules! define_ahci {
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

hermes_dt::dt_foreach_okay_hermes_ahci_pci!(define_ahci);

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
    hermes_dt::dt_foreach_okay_hermes_ahci_pci!(try_node);
    let _ = first;
    found
}
