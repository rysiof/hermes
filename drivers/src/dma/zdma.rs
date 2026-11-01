//! Xilinx's ZDMA, of which the words are in `hermes_kcore::dma::zdma`. A ZynqMP has two sets of eight
//! channels, one on the full power domain and one on the low power one, each channel with a register block and an
//! interrupt of its own.
//!
//! A single block goes in registers, the "simple" mode. A chain's a list of descriptors for each side. QEMU's model
//! does it all in the write that enables it, and reports nothing about the bus: its only failure is
//! a descriptor at a place that's not a multiple of its size, as that's refused before it's read.

use super::{Controller, DeviceMemory, Hardware, clean_for_device, device_address, read32, write32};
use crate::bus::IrqCell;
use hermes_kcore::dma::zdma::{
    CTRL0_POINT_MEMORY, CTRL2_ENABLE, Descriptor, ISR_ALL, ISR_DONE, ISR_ERRORS, capabilities, data_attributes,
    descriptors,
};
use hermes_kcore::dma::{Block, Capabilities, DmaError, Setup};
use hermes_kcore::irq::IrqClaim;

const ISR: usize = 0x100;
const IDS: usize = 0x10c;
const IEN: usize = 0x108;
const CTRL0: usize = 0x110;
const DATA_ATTR: usize = 0x120;
const SRC_DSCR_WORD0: usize = 0x128;
const DST_DSCR_WORD0: usize = 0x138;
const SRC_START_LSB: usize = 0x158;
const SRC_START_MSB: usize = 0x15c;
const DST_START_LSB: usize = 0x160;
const DST_START_MSB: usize = 0x164;
const TOTAL_BYTE: usize = 0x188;
const IRQ_SRC_ACCT: usize = 0x190;
const IRQ_DST_ACCT: usize = 0x194;
const CTRL2: usize = 0x200;

const LIST: usize = hermes_config::DMA_MAX_BLOCKS as usize;

#[repr(C, align(64))]
#[derive(Clone, Copy)]
pub struct Lists {
    source: [Descriptor; LIST],
    dest: [Descriptor; LIST],
}

const EMPTY: Descriptor = Descriptor {
    address: 0,
    size: 0,
    attributes: 0,
};

pub struct Engine<const CHANNELS: usize> {
    base: usize,
    stride: usize,
    bus_bytes_log2: u32,
    lists: DeviceMemory<Lists, CHANNELS>,
    /// A bit for each channel whose next chain is to start where a descriptor can't be.
    misaligned: IrqCell<u32>,
}

impl<const CHANNELS: usize> Engine<CHANNELS> {
    pub const fn new(base: usize, stride: usize, bus_bits: u32) -> Self {
        Self {
            base,
            stride,
            bus_bytes_log2: (bus_bits / 8).trailing_zeros(),
            lists: DeviceMemory::new(
                [Lists {
                    source: [EMPTY; LIST],
                    dest: [EMPTY; LIST],
                }; CHANNELS],
            ),
            misaligned: IrqCell::new(0),
        }
    }

    fn register(&self, channel: u32, offset: usize) -> usize {
        self.base + channel as usize * self.stride + offset
    }

    fn write_address(&self, channel: u32, low: usize, high: usize, address: u64) {
        write32(self.register(channel, low), address as u32);
        write32(self.register(channel, high), (address >> 32) as u32);
    }

    /// Off and quiet, whatever it was doing.
    pub fn init(&self) -> Result<(), i32> {
        for channel in 0..CHANNELS as u32 {
            write32(self.register(channel, CTRL2), 0);
            write32(self.register(channel, IDS), ISR_ALL);
            write32(self.register(channel, ISR), ISR_ALL);
        }
        Ok(())
    }

    /// Has this channel's next chain fail, on the one thing QEMU's model can report: a list of descriptors
    /// not aligned to their size. It's for testing what comes of a device saying it can't.
    pub fn misalign_next_chain(&self, channel: u32) {
        self.misaligned.with(|bits| *bits |= 1 << channel);
    }

    /// What's the same for one block and a chain, and starts it.
    fn go(&self, channel: u32, setup: &Setup, control: u32) {
        write32(self.register(channel, DATA_ATTR), data_attributes(setup));
        write32(self.register(channel, CTRL0), control);
        write32(self.register(channel, TOTAL_BYTE), u32::MAX);
        let _ = read32(self.register(channel, IRQ_SRC_ACCT));
        let _ = read32(self.register(channel, IRQ_DST_ACCT));
        write32(self.register(channel, ISR), ISR_ALL);
        write32(self.register(channel, IEN), ISR_DONE | ISR_ERRORS);
        write32(self.register(channel, CTRL2), CTRL2_ENABLE);
    }
}

impl<const CHANNELS: usize> Hardware for Engine<CHANNELS> {
    fn capabilities(&self) -> Capabilities {
        capabilities(CHANNELS as u32, LIST, self.bus_bytes_log2)
    }

    fn start_block(&self, channel: u32, setup: &Setup, block: &Block) -> Result<(), DmaError> {
        for (start, address) in [(SRC_DSCR_WORD0, block.source), (DST_DSCR_WORD0, block.dest)] {
            self.write_address(channel, start, start + 4, address);
            write32(self.register(channel, start + 8), block.size as u32);
            write32(self.register(channel, start + 12), 0);
        }
        self.go(channel, setup, 1 << 7);
        Ok(())
    }

    fn start_chain(&self, channel: u32, setup: &Setup, blocks: &[Block]) -> Result<(), DmaError> {
        let lists = self.lists.channel(channel);
        descriptors(blocks, &mut lists.source, &mut lists.dest)?;
        clean_for_device(core::ptr::from_ref(lists), 1);
        let mut source = device_address(lists.source.as_ptr() as usize);
        let dest = device_address(lists.dest.as_ptr() as usize);
        if self
            .misaligned
            .with(|bits| core::mem::replace(bits, *bits & !(1 << channel)))
            & 1 << channel
            != 0
        {
            source += 8;
        }
        self.write_address(channel, SRC_START_LSB, SRC_START_MSB, source);
        self.write_address(channel, DST_START_LSB, DST_START_MSB, dest);
        self.go(channel, setup, 1 << 7 | CTRL0_POINT_MEMORY);
        Ok(())
    }

    fn stop(&self, channel: u32) {
        write32(self.register(channel, CTRL2), 0);
    }

    fn is_busy(&self, channel: u32) -> bool {
        read32(self.register(channel, CTRL2)) & CTRL2_ENABLE != 0
    }
}

impl<const CHANNELS: usize> Controller<Engine<CHANNELS>, CHANNELS> {
    /// A channel's own line.
    pub fn on_interrupt(&self, channel: u32) -> IrqClaim {
        let register = self.hardware().register(channel, ISR);
        let status = read32(register);
        if status == 0 {
            return IrqClaim::NotMine;
        }
        write32(register, status);
        if status & ISR_ERRORS != 0 {
            self.on_error(channel, DmaError::Fault(status & ISR_ERRORS));
        } else if status & ISR_DONE != 0 {
            self.on_done(channel);
        }
        IrqClaim::Handled
    }
}

macro_rules! define_zdma {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::dma::DmaRef;
            use hermes_kcore::device::Device;

            const CHANNELS: usize = hermes_dt::nodes::$node::DMA_CHANNELS as usize;

            pub static CONTROLLER: Controller<Engine<CHANNELS>, CHANNELS> = Controller::new(Engine::new(
                hermes_dt::nodes::$node::REG_ADDR,
                hermes_dt::nodes::$node::CHANNEL_STRIDE as usize,
                hermes_dt::nodes::$node::BUS_WIDTH,
            ));
            static API: DmaRef = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CONTROLLER.hardware().init()
            }

            /// `arg` is the channel.
            pub fn interrupt(arg: usize) -> IrqClaim {
                CONTROLLER.on_interrupt(arg as u32)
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

hermes_dt::dt_foreach_okay_xlnx_zynqmp_dma_1_0!(define_zdma);
