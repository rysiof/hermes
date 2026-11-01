//! PCI Express: what's in the hierarchy, wherever it is.
//!
//! ```ignore
//! let function = hermes::pcie::find(0x1234, 0x11e8, 0).unwrap();
//! let bar = hermes::pcie::bar(function.bdf, 0)?.unwrap();
//! ```

pub use hermes_drivers::pcie::{
    BarKind, COMMAND_BUS_MASTER, COMMAND_INTX_DISABLE, COMMAND_IO, COMMAND_MEMORY, Ecam, IoRegs, bar, capability,
    enable, find, for_each, interrupt_pin, place_io, walked,
};
pub use hermes_kcore::pcie::{Bar, Bdf, ConfigSpace, Function, PcieError, Walked};
