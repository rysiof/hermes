//! A Kvaser PCIcan, as QEMU's `kvaser_pci`: an SJA1000 behind a PLX or AMCC bridge chip on PCI, and
//! Zephyr's `can_kvaser_pci`. Its registers are I/O ports. Those of the bridge are whole words, and
//! it passes the chip's interrupt on to INTx only once it's told to.

use super::{CanRef, Controller};
use crate::pcie::{self, IoRegs};
use hermes_kcore::can::sja1000::{IR_DOI, IR_RI, Sja1000};

const VENDOR: u16 = 0x10e8;
const DEVICE: u16 = 0x8406;

const BAR_BRIDGE: u8 = 0;
const BAR_CHIP: u8 = 1;
const BAR_XILINX: u8 = 2;
/// The room each of those gets.
const BRIDGE_SPAN: u16 = 0x80;
const CHIP_SPAN: u16 = 0x80;

const S5920_INTCSR: usize = 0x38;
const INTCSR_ADDON_INTENABLE: u32 = 1 << 13;

/// A 16 MHz crystal, and the chip works from half of that.
const CORE_CLOCK: u32 = 8_000_000;

pub type Chip = Controller<Sja1000<IoRegs>>;

/// The ones that hand over frames, and that lost some.
const INTERRUPTS: u32 = IR_RI | IR_DOI;

pub const fn new(io_base: u16) -> Chip {
    Controller::new(
        Sja1000::with_interrupts(IoRegs(io_base + BRIDGE_SPAN), INTERRUPTS),
        CORE_CLOCK,
    )
}

pub struct Card {
    pub chip: Chip,
    instance: usize,
    io_base: u16,
}

impl Card {
    pub const fn new(instance: usize, io_base: u16) -> Self {
        Self {
            chip: new(io_base),
            instance,
            io_base,
        }
    }

    pub fn init(&self) -> Result<(), i32> {
        const ENODEV: i32 = 19;
        const EIO: i32 = 5;
        let function = pcie::find(VENDOR, DEVICE, self.instance).ok_or(-ENODEV)?;
        pcie::place_io(function.bdf, BAR_BRIDGE, self.io_base);
        pcie::place_io(function.bdf, BAR_CHIP, self.io_base + BRIDGE_SPAN);
        pcie::place_io(function.bdf, BAR_XILINX, self.io_base + BRIDGE_SPAN + CHIP_SPAN);
        self.chip.init().map_err(|_| -EIO)?;
        IoRegs(self.io_base).write32(S5920_INTCSR, INTCSR_ADDON_INTENABLE);
        Ok(())
    }
}

macro_rules! define_kvaser {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static CARD: Card = Card::new(node::INSTANCE as usize, node::IO_BASE as u16);
            static API: CanRef = &CARD.chip;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CARD.init()
            }

            /// Whether or not there are frames for this: the line may be shared.
            pub fn on_interrupt(_arg: usize) -> hermes_kcore::irq::IrqClaim {
                CARD.chip.drain();
                hermes_kcore::irq::IrqClaim::Handled
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_kvaser_pcican!(define_kvaser);
