//! QEMU's `edu` device, with `-device edu`, in the style of Zephyr's drivers. It's not a part you can buy, it's for
//! teaching, and what it does is what `hermes_kcore::dma::edu` says. It's a real bus master though,
//! going through PCI's bus mastering, and interrupting by a real MSI, which this turns on. INTx isn't
//! routed to anything here.
//!
//! As a controller it's a sorry thing: one channel, between memory and its buffer of 4 KiB, 100 ms of
//! virtual time per block, no memory-to-memory copy, and nothing can stop or report anything about one once it's started.

use super::{Controller, Hardware};
use crate::storage::pci;
use core::sync::atomic::{AtomicUsize, Ordering};
use hermes_kcore::dma::edu::{
    COMMAND_RUN, IDENTIFICATION, IDENTIFICATION_MASK, INTERRUPT_DMA, capabilities, registers,
};
use hermes_kcore::dma::{Block, Capabilities, DmaError, Setup};
use hermes_kcore::irq::IrqClaim;

const VENDOR: u16 = 0x1234;
const DEVICE_ID: u16 = 0x11e8;

const COMMAND_REGISTER: usize = 0x04;
const COMMAND_MEMORY_AND_BUS_MASTER: u16 = 1 << 1 | 1 << 2;
const STATUS_REGISTER: usize = 0x04;
const STATUS_HAS_CAPABILITIES: u32 = 1 << (16 + 4);
const CAPABILITIES_POINTER: usize = 0x34;
const CAPABILITY_MSI: u8 = 0x05;

const FIRST_VECTOR: u32 = 32;
const MSI_ADDRESS: u32 = 0xfee0_0000;
const MSI_ENABLE: u16 = 1;

const ID: usize = 0x00;
const INTERRUPT_STATUS: usize = 0x24;
const INTERRUPT_ACK: usize = 0x64;
const SOURCE: usize = 0x80;
const DEST: usize = 0x88;
const COUNT: usize = 0x90;
const COMMAND: usize = 0x98;

pub struct Engine {
    /// Where its registers were put, or 0 if it's not there.
    base: AtomicUsize,
    bar_address: usize,
    line: u32,
}

impl Engine {
    pub const fn new(bar_address: usize, line: u32) -> Self {
        Self {
            base: AtomicUsize::new(0),
            bar_address,
            line,
        }
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: its first region, placed by `init`, as this isn't reached if that failed.
        unsafe { ((self.base.load(Ordering::Relaxed) + offset) as *const u32).read_volatile() }
    }

    fn write(&self, offset: usize, value: u32) {
        // SAFETY: as in `read`.
        unsafe { ((self.base.load(Ordering::Relaxed) + offset) as *mut u32).write_volatile(value) }
    }

    fn read64(&self, offset: usize) -> u64 {
        // SAFETY: as in `read`. These registers take this width.
        unsafe { ((self.base.load(Ordering::Relaxed) + offset) as *const u64).read_volatile() }
    }

    fn write64(&self, offset: usize, value: u64) {
        // SAFETY: as in `read64`.
        unsafe { ((self.base.load(Ordering::Relaxed) + offset) as *mut u64).write_volatile(value) }
    }

    /// Finds it, places its registers, lets it reach memory and sets its interrupt to come as a message.
    pub fn init(&self) -> Result<(), i32> {
        let device = pci::find(VENDOR, DEVICE_ID).ok_or(-19)?;
        device.map_bar0(self.bar_address);
        let command = device.config_read32(COMMAND_REGISTER) as u16;
        device.config_write16(COMMAND_REGISTER, command | COMMAND_MEMORY_AND_BUS_MASTER);
        self.base.store(self.bar_address, Ordering::Relaxed);
        if self.read(ID) & IDENTIFICATION_MASK != IDENTIFICATION {
            return Err(-19);
        }
        let capability = msi_capability(&device).ok_or(-19)?;
        let destination = crate::timer::lapic::id();
        device.config_write32(capability + 4, MSI_ADDRESS | destination << 12);
        device.config_write32(capability + 8, 0);
        device.config_write16(capability + 12, (self.line + FIRST_VECTOR) as u16);
        device.config_write16(capability + 2, MSI_ENABLE);
        Ok(())
    }
}

/// Walks a device's list of capabilities for that one. Each is two bytes at least, so it can't take forever,
/// but it's a device's word, so this stops at the most there could be.
fn msi_capability(device: &pci::Device) -> Option<usize> {
    if device.config_read32(STATUS_REGISTER) & STATUS_HAS_CAPABILITIES == 0 {
        return None;
    }
    let mut at = (device.config_read32(CAPABILITIES_POINTER) & 0xfc) as usize;
    for _ in 0..48 {
        if at == 0 {
            return None;
        }
        let word = device.config_read32(at);
        if word as u8 == CAPABILITY_MSI {
            return Some(at);
        }
        at = (word >> 8 & 0xfc) as usize;
    }
    None
}

impl Hardware for Engine {
    fn capabilities(&self) -> Capabilities {
        capabilities(hermes_config::DMA_MAX_BLOCKS as usize)
    }

    fn start_block(&self, _channel: u32, setup: &Setup, block: &Block) -> Result<(), DmaError> {
        let values = registers(setup.direction, block)?;
        self.write64(SOURCE, values.source);
        self.write64(DEST, values.dest);
        self.write64(COUNT, values.count);
        self.write64(COMMAND, values.command);
        Ok(())
    }

    /// There's nothing to tell it that it would listen to: it's going to do what it was told, in its own time.
    fn stop(&self, _channel: u32) {}

    fn is_busy(&self, _channel: u32) -> bool {
        self.read64(COMMAND) & COMMAND_RUN != 0
    }
}

impl<const CHANNELS: usize> Controller<Engine, CHANNELS> {
    pub fn on_interrupt(&self) -> IrqClaim {
        let status = self.hardware().read(INTERRUPT_STATUS);
        if status & INTERRUPT_DMA == 0 {
            return IrqClaim::NotMine;
        }
        self.hardware().write(INTERRUPT_ACK, INTERRUPT_DMA);
        self.on_done(0);
        IrqClaim::Handled
    }
}

macro_rules! define_edu {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::dma::DmaRef;
            use hermes_kcore::device::Device;

            pub static CONTROLLER: Controller<Engine, 1> = Controller::new(Engine::new(
                hermes_dt::nodes::$node::BAR_ADDRESS as usize,
                hermes_dt::nodes::$node::IRQ,
            ));
            static API: DmaRef = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CONTROLLER.hardware().init()
            }

            pub fn interrupt(_arg: usize) -> IrqClaim {
                CONTROLLER.on_interrupt()
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PostKernel,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_edu_pci!(define_edu);
